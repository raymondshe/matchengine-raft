# Grid Trading Service — Functional Specification

| Field | Value |
|---|---|
| Status | **Proposed — for review** |
| Version | `grid-v1` draft, 2026-12-30 |
| Products | **Spot (primary MVP demo/test target: existing GBP/USD and SPYI/USD symbols)**, Perpetual (USDT linear), Delivery futures (inverse); optional ForEx adapter |
| Companion documents | [Architecture design](./GRID_TRADING_ARCHITECTURE.md) · [Product API reference](../API_REFERENCE.md) |
| Normative terms | “Must” is required for V1; “should” is a release gate unless explicitly waived; “may” is optional. |

This document defines the customer-facing behaviour of the grid trading service. It does not define
Raft commands, snapshot layouts or deployment mechanics; those are in the
[architecture design](./GRID_TRADING_ARCHITECTURE.md).

## 1. Purpose and scope

A grid strategy divides a configured price band into discrete price levels and maintains resting
limit orders on those levels. A buy fill at a level creates a sell at the next level above; a sell
fill creates a buy at the next level below. The result is a rules-based range strategy that harvests
oscillation while making its range, inventory, leverage and exit rules explicit.

The service must let a customer create, monitor, pause, stop, close and audit a grid strategy on:

1. **Spot** — long-only inventory grid using the spot ledger and spot engine.
2. **Perpetual** — long, short or neutral grid on the one-way net, isolated-margin linear perpetual
   product using the perp ledger and perp engine.
3. **Delivery futures** — long, short or neutral grid on the inverse, base-coin-margined delivery
   product, bounded by the contract's expiry lifecycle.

### 1.1 Goals

| ID | Goal |
|---|---|
| G1 | A grid strategy is durable and survives BFF, worker, dispatcher, ingestor, ledger leader and engine restarts without duplicate or lost child orders. |
| G2 | Grid funds and positions are isolated per strategy; one grid cannot spend another grid's or the parent's collateral, and liquidation, stop or close of one grid cannot affect another. |
| G3 | Normal grid operation is fill-driven and deterministic: the ledger records a fill and its replenishment order atomically, without polling a clock. |
| G4 | Customer-visible behaviour is consistent across the three products while preserving product-specific risk: spot has no shorting, perpetual has funding/liquidation, delivery has expiry/settlement. |
| G5 | Every state change is attributable to a user command or a recorded market/engine decision, with exact decimals, idempotency keys and a readable audit trail. |
| G6 | The design stays inside the current architecture: balance-agnostic engine, separate product ledgers and release trains, existing dispatchers/ingestors, and no clock in engine/ledger `apply`. |

### 1.2 Non-goals for V1

- Profit guarantees, backtesting, strategy recommendations, “AI” parameter optimisation, copy
  trading or leaderboards.
- Market making, DCA, martingale, arbitrage, combo or portfolio strategies.
- Cross-margin, portfolio margin, hedge-mode positions, borrowing/lending or multi-asset collateral.
- Grid strategies on options.
- Binance/OKX/Bybit grid-bot API compatibility. The native grid API is additive; existing product
  routes keep their behaviour.
- Server-side custody of user API secrets or trading on behalf of a user outside the authenticated
  user scope.
- Automatic/unrequested external top-ups, negative balances or cross-strategy loss mutualisation.
  User-directed add-funds and take-funds transfers on a running grid are V1 features (§6.9).

## 2. Industry benchmark

The feature set below was checked against public exchange help and API documentation in December
2026. Parameter names, limits and regional availability vary by account and can change; these are
product-pattern inputs, not a compatibility promise.

| Capability | Binance | OKX | Bybit | Bitget | Gate | Adopt in `grid-v1` |
|---|---|---|---|---|---|---|
| Spot grid | Yes; arithmetic/geometric, upper/lower, grid count, investment, trigger, SL/TP | Yes; spot grid, manual or AI/backtest parameters, SL/TP | Yes; spot grid, range, trailing up, SL/TP | Spot grid API with range/interval, trigger, TP/SL | Spot grid and leveraged margin grid | **Yes** — spot long-only, arithmetic/geometric, trigger, SL/TP |
| Futures/contract grid | Futures grid with long/short/neutral, isolated or cross margin, leverage, initial position | Futures grid, long/short/neutral, leverage/margin, TP/SL | Futures grid, neutral/long/short, leverage, trailing up/down, trailing stop | Spot and futures grid APIs; neutral futures grid; leverage | Futures grid and leverage/margin grid | **Yes** — perp long/short/neutral on existing isolated one-way product; leverage per strategy |
| Delivery/dated futures grid | COIN-M quarterly products exist; grid availability is product/region dependent and can be suspended | Futures grid covers perpetual and futures contracts where enabled | Futures grid is available on supported contracts | Futures grid category covers supported futures | Futures/margin grids cover supported contracts | **Yes** — delivery long/short/neutral with expiry gates; no promise of perpetual-style availability |
| Grid spacing | Arithmetic or geometric; profit/grid preview | Equal investment split, custom range/count | Configurable range and grid count | Price interval/range and count | Range/count/leverage | **Yes** — arithmetic or geometric, tick-exact preview |
| Entry timing | Trigger price starts the grid | Trigger/start parameters | Trigger/start price | Trigger price | Trigger price | **Yes** — optional start trigger, using last trade for spot and mark for derivatives |
| Exit automation | Stop-loss and take-profit; trailing up for spot; trailing up/down for futures | TP/SL and optional trailing | SL/TP, trailing up/down, and futures trailing stop on equity | TP/SL, trailing options | SL/TP and trailing grid | **V1 SL/TP + range action; trailing grid in Phase 3** |
| Running-strategy changes | Edit parameters, add margin, profit transfer | Amend/create/cancel bots, sub-orders read APIs | Edit and manage bots | Dedicated modify-bot/modify-grid-interval APIs; auto-cancel on failed modify | Edit/stop bots | **V1 add/take funds and risk edits; safe structural edit and trailing in Phase 3** |
| Automation/API | Bot APIs and public bot endpoints | Grid bot API with create/amend/query and sub-orders | Bot APIs | Full grid bot lifecycle API with trigger/TP/SL/leverage | Bot APIs | **Yes** — native REST + private stream; no exchange clone |
| Risk disclosure | Leverage, liquidation, funding, SL not guaranteed | Leverage/liquidation and trigger caveats | Leverage/liquidation/trailing-stop caveats | Leverage/liquidation | Leverage/liquidation | **Yes** — explicit worst-case margin, liquidation price, stale-mark and trigger-not-guaranteed messages |

### 2.1 What customers expect versus what we should deliberately reject

Customers expect a simple create preview, an honest “profit per grid” estimate after fees, visibility
of every child order, and safe exits. The important table stakes are: **per-strategy isolation,
precise accounting, deterministic recovery, start trigger, TP/SL, pause/stop/close, and clear risk
disclosure** for all three products.

We should deliberately reject the “black box” pattern of unconstrained martingale, automatic
re-entry after liquidation, and hidden cross-account margin. We should also reject exchange-style
“trailing stop on equity” in V1: equity-based triggers depend on an off-ledger mark stream and can
race funding/liquidation; a mark-price SL/TP and an optional price-range trailing grid are
auditable and sufficient for the first release.

## 3. Product principles

1. **The plan is explicit.** The customer sees the grid lines, price rounding, quantity per level,
   maximum inventory/position, worst-case initial margin, fee reserve and liquidation price before
   confirming.
2. **The ledger is the source of truth.** Balances, holds, positions, child orders, fills, PnL and
   strategy status are authoritative in the relevant product ledger. Projections and UI caches are
   disposable.
3. **Isolation is non-negotiable.** Every grid has a dedicated strategy sub-account within its
   parent user's ledger cell. Manual orders, other grids, liquidation and withdrawals cannot consume
   its funds or close its position except through the explicit rules in this document.
4. **Exits are fences, not suggestions.** Pause, stop, close, SL/TP, expiry and liquidation stop new
   child creation first, then drain or cancel existing children. A late fill can update accounting
   but can never spawn a new grid order.
5. **Product risk wins.** A grid never bypasses a product gate: spot market hours and close-only,
   perp stale-mark/price-band/margin/liquidation gates, and delivery close-only/expiry/settlement
   gates apply before any child intent is created and again at ledger `apply`.
6. **No invented prices.** Triggers, marks, fees and PnL use recorded observations and replicated
   product rules. A trigger is a condition, not an execution-price guarantee.

## 4. Supported products and semantics

A strategy targets exactly one product symbol or delivery contract. Multi-symbol or portfolio grids
are out of scope.

| Product | Ledger/authority | Direction modes | Funding/accounting | Constraints |
|---|---|---|---|---|
| **Spot (MVP demo target)** | Spot ledger cell (`ledger/`) using the target's replicated symbol config | `long` only (inventory grid; no short) | Base/quote balances using the target's real asset ids, price tick and lot step (e.g. GBP/USD tick `0.00001`, lot `0.01`; SPYI/USD tick `0.01`, lot `1`), 2 bps fee buffer | Must never sell more base than the strategy owns (including fee asset); respects spot `marketHours` and close-only gate; child orders carry the target's engine symbol id and ledger target. **Primary demo/test targets: `gbpusd` (GBP/USD) and `spyiusd` (SPYI/USD)** |
| **ForEx (optional adapter)** | Spot ledger cell (`ledger/`) with `Product::ForEx` rules | `long` only | Base/quote fiat inventory rules supported by `grid-core`/ledger, not the MVP demo fixture | Not used by the current lab demo; reserved for a future FX target |
| **Perpetual** | Perp ledger cell (`perp_ledger/`) | `long`, `short`, `neutral` | USDT isolated margin, worst-case initial margin, funding accrual, liquidation/ADL/insurance | One-way net position in the strategy account; leverage `1..max_leverage`; mark-based triggers and health gates |
| **Delivery futures** | Delivery ledger cell (`delivery_ledger/`) | `long`, `short`, `neutral` | Inverse contract multiplier, base-coin margin/fees/PnL, no funding, settlement | One-way net position; `Trading → CloseOnly → ExpiryHalt → Settling → Settled` gates; forced stop at cutoff/expiry |

### 4.1 Strategy account

Every grid creates one strategy sub-account owned by the requesting user and scoped to the same
product and ledger cell as the parent:

- **Spot:** a sub-account holding the base and quote assets used by the grid. Deposits from the
  parent are internal atomic transfers; they are not new deposits and do not change total user
  liabilities.
- **Perpetual:** an isolated sub-account holding USDT collateral and a position keyed by
  `(strategy account, instrument)`. It has its own margin, entry price, realized/unrealized PnL,
  liquidation price, funding index and conditional/liquidation eligibility.
- **Delivery:** an isolated base-coin sub-account holding margin and a position keyed by
  `(strategy account, contract)`. It has its own margin, entry price, PnL and settlement record.

The user's parent account remains the external wallet. While a grid is working, the user can move
funds between the parent and the strategy account in both directions by explicit idempotent internal
ledger transfer (§6.9). The product wallet view aggregates the parent and all of the user's strategy
accounts; a per-sub-account detail view attributes balances, positions, fees, funding, realized PnL,
liquidation and live transfers to one grid.

The engine continues to see ordinary orders. The order's beneficial owner remains the parent user
for self-trade prevention (STP); the ledger maps the engine sequence to the strategy account and
child order. Engine order records do not need grid logic.

## 5. Strategy configuration

All prices, quantities and amounts are exact decimal strings. Values must satisfy the symbol's
replicated precision, tick, lot, min-notional, leverage and position limits; the API rejects values
that cannot be represented rather than rounding them silently.

### 5.1 Core fields

| Field | Applies to | Rule |
|---|---|---|
| `client_strategy_id` | all | Caller-chosen idempotency key, unique per user/product; retry with identical terms returns the same strategy, changed terms conflict |
| `product` / `symbol` | all | `spot`, `perp` or `delivery` plus the canonical public symbol; delivery symbols are date-qualified contracts and must be currently tradeable |
| `mode` | all | Spot: `long`. Perp/delivery: `long`, `short`, `neutral`. Mode is immutable for a strategy revision except through a full stop/recreate in V1 |
| `lower_price`, `upper_price` | all | `0 < lower < upper`, both exact tick multiples; the band must have at least two valid levels |
| `grid_count` | all | Number of child price levels strictly inside the band; operator-configurable range (default 2..200, hard cap 1,000). Server validates that distinct tick-rounded levels exist |
| `spacing` | all | `arithmetic` (equal price intervals) or `geometric` (equal price ratios); generated levels are rounded to the tick and de-duplicated; more than one grid interval may collapse at very tight bands and is rejected if distinct levels fall below 2 |
| `quantity_per_grid` | all | Positive base quantity for spot/perp, or integer contract count for delivery; exact lot/step multiple. This is the quantity of a full child order before any product fee adjustment |
| `reference_price` | all | Required for an immediate grid and mutually exclusive with `start_trigger`; the price used to decide initial buys/sells and initial inventory. Must be inside `(lower_price, upper_price)` and a tick multiple |
| `start_trigger` | all | Optional `{price, direction: "above" or "below"}`. Mutually exclusive with `reference_price`; creates an `armed` strategy with no funds moved or children. Activation builds the plan from the first accepted observation at/after the trigger (see §6.2) |
| `initial_position` | perp/delivery | Optional; default and bounds depend on mode in §5.3. Must be step-aligned |
| `leverage` | perp/delivery | Integer or exact decimal within `1..instrument.max_leverage`; effective margin tier uses the existing worst-case tier rule. Immutable for a strategy revision |
| `take_profit_price`, `stop_loss_price` | all | Optional relative to the expected direction: TP is above the activation reference (long/neutral) or below for short; SL is below (long/neutral) or above for short. Must be tick-aligned and pass product band checks. Trigger source is last trade for spot and healthy mark for perp/delivery |
| `range_action` | all | `wait` (default: keep working only levels inside the band), `pause` (cancel working children and pause when price leaves the band) or `close` (stop, cancel and close position/inventory). Delivery defaults to `wait` and always stops at lifecycle gates |
| `trigger_source` | derived | Spot uses last trade; perp/delivery use healthy mark. A client cannot request a close-only or stale source |
| `fee_asset_policy` | product | Not set per grid; the symbol's replicated ledger/engine fee policy applies |

`quantity_per_grid` determines the risk granularity and is the V1 source of truth. “Auto” investment
allocation is a preview helper in V1: the terminal may suggest a grid count/quantity from a budget
using the same formula in §5.2, but creation always sends explicit values verified by the ledger.

### 5.2 Price levels and preview

For `N = grid_count`, the band is divided into `N + 1` intervals. Child price levels are the `N`
interior points:

```text
arithmetic:  P_i = round_tick(lower + (upper - lower) * i / (N + 1))
geometric:   P_i = round_tick(lower * (upper / lower)^(i / (N + 1)))
             for i = 1..N
```

`P_1` is the lowest level and `P_N` the highest. The lower and upper bounds are exhaustion/warning
boundaries, not order prices. The preview returns `levels[]`, `spacing_actual[]`, estimated net
profit per matched grid after maker/taker fees, required base/quote or collateral, maximum
inventory/position, worst-case initial margin and the estimated liquidation price for derivatives.
Fees use the current replicated symbol rate and are labelled as estimates; actual fills use ledger
rates.

### 5.3 Initial orders and position

At activation with accepted reference `R` (inside the band, not exactly on a level):

- levels with `P_i < R` receive a buy child of `quantity_per_grid`;
- levels with `P_i > R` receive a sell child of `quantity_per_grid`;
- if `R` equals a level, that level is initially dormant; it activates only after price moves away
  and returns, avoiding an immediate taker fill;
- initial orders are post-only where the product supports post-only. If the engine rejects a
  post-only order because the market moved during activation, that rung remains dormant and is
  re-evaluated at the next valid observation; it is not converted into a taker order.

The mode fixes the allowed inventory/position bounds:

| Mode | Initial position default | Bound | Meaning |
|---|---|---|---|
| **Spot long** | Quote buys; base sells require portfolio inventory funded with the strategy. Initial base is the quantity needed for all sell rungs above `R`, plus the configured fee reserve. | Position (base) must never go below zero. | The strategy sells inventory as price rises and buys as price falls. No borrowing or shorting. |
| **Perp/delivery long** | `+quantity_per_grid × (# sell levels above R)`; user may add an `initial_position` up to the long bound if they want to hold a base long at the upper boundary. | Signed position must stay `>= 0`; worst-case long is `initial + q × (# buy levels below R)`. | Directionally long grid; sells reduce/open from the initial long, buys add. |
| **Perp/delivery short** | `-quantity_per_grid × (# buy levels below R)`; user may make it more negative up to the short bound if they want to hold a base short at the lower boundary. | Signed position must stay `<= 0`; worst-case short magnitude is `abs(initial) + q × (# sell levels above R)`. | Directionally short grid; buys reduce, sells add. |
| **Perp/delivery neutral** | `0` | Both long and short allowed; worst-case long `q × (# buy levels below R)`, worst-case short `-q × (# sell levels above R)`. | One-way net position can cross zero; non-reduce-only child orders may flip only when margin and product rules permit. |

For spot, sell-order sizing is reduced to the exact deliverable base quantity after the symbol's fee
policy and lot step; a replenishment that would require base the strategy does not own is rejected
in ledger `apply` and enters `stopping` with `fence_target=pause` and an error reason rather than
underflowing. For derivatives, fees are reserved in the product's fee asset and do not change
contract count.

### 5.4 Required funding

When a strategy activates, the ledger computes and locks the complete resource envelope from the
activation plan:

- **Spot:** base inventory required to fund the initial sell rungs above the activation reference,
  plus quote required to fund the initial buy rungs below it, plus a worst-case fee buffer. Fill
  proceeds and acquired base fund the opposite child; no amount is double-used in a reservation.
  The strategy can never need a top-up merely because the band oscillates.
- **Perp:** isolated initial margin for the maximum absolute signed position over the band using the
  worst-case margin tier, plus worst-case maker/taker fee reserve for the bounded working set. A
  price move beyond the band can still cause liquidation; funding is not a guarantee against market
  risk.
- **Delivery:** base-coin inverse initial margin for the maximum absolute signed contract position,
  plus base-coin fee reserve.

Funding is transferred from the parent user to the strategy account atomically with activation in
the leaf ledger. If the parent lacks funds, activation fails with no orders created and no partial
transfer. An `armed` strategy created with `start_trigger` has not moved funds and has no child
orders; the transfer, plan creation and initial children are committed together in the entry that
accepts the trigger observation. While a strategy is active, its budget is unavailable to the
parent and other strategies except through the explicit live transfer rules in §6.9; cancellation
returns only free balances after child orders and positions are settled (or leaves margin/inventory
backing a residual position in the strategy account until it is closed).

### 5.4.1 Required reserve and takeable balance

At every committed ledger state the strategy account has a deterministic, product-computed
`required_reserve` per asset. It is derived from committed state only—working child holds, the
committed ladder/replenishment envelope for the remaining levels, fee reserve for remaining cycles
and (for derivatives) margin for the current position plus worst-case remaining ladder margin and
an operator-configured health buffer. It never reads a wall clock or an external price.

- **Spot / ForEx:** `required_reserve(asset)` = the as-yet-unheld portion of the envelope needed
  to fund the remaining sell/base and buy/quote rungs (buy rungs valued at `price × quantity`) +
  the remaining worst-case fee buffer. Holds for working children are already moved to the Held
  bucket and are therefore outside `free_balance`; they are not subtracted twice. This preserves
  the activation guarantee: taking funds cannot leave a future oscillator cycle unfunded.
- **Perp/delivery:** `required_reserve` = margin for the authoritative open position + worst-case
  additional margin if the remaining working ladder fills adversely + remaining fee reserve +
  `min_health_buffer`, evaluated against the fresh healthy mark recorded in the ledger.

The `takeable` amount for an asset is `max(0, free_balance − required_reserve)`, where
`free_balance` is the product's Available (unencumbered) balance after holds, used margin and
unrealized loss.
Free balance above the reserve is cash/collateral the user may take while the grid is working,
including realized grid profit and any funds they previously added. The BFF displays `free`,
`reserved` and `takeable` per asset; ledger `apply` is authoritative and recomputes them at the
entry that commits the transfer.

### 5.5 Immutable and editable fields

`product`, `symbol`, `mode`, `spacing`, `lower_price`, `upper_price`, `grid_count`,
`quantity_per_grid`, `leverage`, `initial_position` and `client_strategy_id` are immutable for a
strategy revision. `start_trigger` is mutable only before activation. `take_profit_price`,
`stop_loss_price` and `range_action` are mutable while armed or active by writing a new revision;
the new risk levels take effect after the ledger accepts the revision. Structural changes require
Phase 3's fenced pause-edit-resume (§7.4). A stopped strategy is never mutated; create a new one
using the strategy account's returned funds.

## 6. Lifecycle and execution

### 6.1 States

```text
  create ── immediate ────────────────────────────► active
    │                                                │  ▲
    ├─ start_trigger ─► armed ── accepted trigger ───┘  │ resume
    │                    │                              │
    │                    ├─ cancel before trigger ─► stopped
    │                    └─ activation failure ─────► failed
    │
    └─ fence from an activated strategy (pause, stop, close, TP/SL, range action, risk,
       liquidation, expiry)
                         │
                         ▼
                      stopping (fence_target = pause | stop | close)
                         ├─ pause drained ───────────► paused ── resume ──► active
                         ├─ stop drained ────────────► stopped
                         ├─ close drained flat ──────► completed
                         ├─ liquidation/ADL ─────────► liquidated
                         └─ delivery expiry/settle ──► expired
```

- **armed** — parameters are validated and the trigger instruction is stored, but no funds have
  moved and no child orders exist (an immediate grid starts directly in `active`). The ledger
  activates it atomically on the first accepted trigger observation. Cancelling an armed strategy
  commits `stopped` with reason `cancelled_before_trigger`; no orders or transfers ever existed.
- **active** — working children exist and fills replenish adjacent levels.
- **stopping** — a durable fence with `fence_target` is in force: no new child orders may be created.
  The ledger is cancelling all working children and, when requested, executing a reduce-only/spot
  close of the remaining position. A crash or dispatcher outage resumes the same work until the
  drain outcome in the diagram is reached.
- **paused** — all working children have been cancelled and no new children can be created. Inventory
  or the derivative position remains in the strategy account, with margin/funding/liquidation and
  expiry rules still applying. Resume returns to `active` after reconciling the current child set.
- **stopped** — non-resumable strategy with no working children. It may retain an inventory/position
  that the customer chose not to close; the strategy account remains visible and can be managed
  close-only through its wallet/account routes until flat.
- **completed** — terminal strategy with no working children and no remaining inventory/position,
  for example after a successful close or when a long grid sold its last inventory at the top.
- **liquidated** — a perp/delivery liquidation event terminated the strategy position. All remaining
  children are cancelled; any residual balance remains in the strategy account for withdrawal.
- **expired** — a delivery strategy reached its contract expiry path; working children were
  cancelled, the residual position was settled by the delivery ledger, and the grid is terminal.
- **failed** — an asynchronous trigger activation failed (for example insufficient funds or an
  out-of-range reference at trigger time) before any transfer or child existed, or a mandatory
  invariant failed before a usable strategy existed. Failure is terminal and audited. A synchronous
  create rejection returns an error and creates no strategy record.

A strategy is never deleted while it has working children, a non-zero position, holds, or unsettled
transfers. Terminal history retention is bounded by the ledger's strategy-retention policy; the API
returns `410 grid_expired` or omits pruned history consistently, and long-term history belongs to a
future read projection.

### 6.2 Activation and trigger

`POST /api/v1/grids` with an immediate grid and a `reference_price` must validate the plan and
activate atomically. With `start_trigger`, the strategy is `armed`; a trusted observer records the
first accepted market observation that crosses the trigger. The ledger validates the trigger
condition, establishes the activation reference from that observation, computes and locks the
required envelope, and creates the initial children in the same entry. If funds are insufficient or
the observation is outside the tradeable band/lifecycle, the entry records `armed → failed` with
`grid_insufficient_funds` or `grid_reference_out_of_range`; no child order is sent and no transfer
occurs. An immediate create that fails validation or funding returns the error synchronously and
creates no strategy.

Trigger rules:

- **Spot:** last-trade price from the configured market-data feed. A stale/no-trade condition does
  not silently activate.
- **Perp and delivery:** healthy, fresh mark price under the instrument's existing age, deviation and
  source-quorum checks. An unhealthy or stale mark cannot trigger, stop-loss or take-profit.
- A trigger is evaluated on transitions from an observed state, not retroactively from historical
  candles. If the market gaps across the trigger, the first accepted observation is used; the UI
  warns that activation price may differ from the trigger price.
- Child orders during activation or replenishment are post-only limit orders. A post-only rejection
  leaves that rung dormant; the strategy does not chase the market with taker orders.

### 6.3 Fill-driven replenishment

For every child fill, the ledger updates the strategy account and grid state in the same replicated
entry that settles the fill:

1. Debit/credit the exact base, quote, margin, fee, funding (if applicable) and PnL through the
   product's existing settlement path.
2. Increase (buy) or decrease (sell) the strategy's signed inventory/position by the filled quantity.
3. Unless a stop/pause/liquidation/expiry fence is already in force, create the opposite-side
   decision for the **filled** quantity at the adjacent level:
   - buy fill at `P_i` → sell at `P_{i+1}` (or no child if `i = N`);
   - sell fill at `P_i` → buy at `P_{i-1}` (or no child if `i = 1`).
4. Reserve the child order's product-specific hold/margin and append its submit outbox record in the
   same ledger entry as the fill settlement.

Partial fills replenish only the filled slice; the unfilled remainder of the source child stays
working. Multiple partial fills can produce multiple opposite child slices at the same level; the
ledger exposes them as separate child orders under one grid and shows an aggregated ladder quantity.
Cancels of an unfilled remainder never create an opposite child.

If the next level already has a working child from another filled slice, the ledger may coalesce
quantities only if the product allows a deterministic amend and the child has not been dispatched;
otherwise it creates a new child with a unique deterministic key. It never silently drops a filled
slice.

A child fill is processed idempotently by the existing engine event identity. Replaying the event
after a crash, snapshot restore or leader change must produce the same grid state and no duplicate
opposite order.

### 6.4 Working outside the band

When the market reaches or crosses `lower_price` or `upper_price`:

- `wait`: existing orders remain; no child is created beyond the level list. A sell fill at the top
  level leaves the remaining inventory and does not create a buy at `P_{N+1}`; a buy fill at the
  bottom level leaves the position and does not create a sell at `P_0`.
- `pause`: the strategy enters `stopping` with `fence_target=pause` and `stop_reason=range_exit`,
  cancels all children, and ends in `paused` with inventory/position retained.
- `close`: the strategy enters `stopping` with `fence_target=close` and `stop_reason=range_exit` and
  attempts to close the strategy position/inventory using the exit rules in §6.6.

For spot, a long grid that sells its entire base inventory at the upper side reaches `completed`
only after all children are cancelled. For derivatives, `wait` can leave an open position outside
the band; the UI must keep showing liquidation distance, funding and margin warnings.

### 6.5 Pause, resume, stop and close

| Action | Fence | Effects |
|---|---|---|
| **Pause** | Enters `stopping` with `fence_target=pause`; increment revision, set `no_new_children`, cancel all working children; wait until no child can fill/create | Ends `paused` when all children are terminal and no close order is working. Existing position remains; funding/liquidation/expiry still apply. |
| **Resume** | Only from `paused` with no working children and no lifecycle/margin halt | Reconciles children and inventory, then recreates the ladder at the configured levels that are not immediately marketable. It does not force a market trade to restore a “target” inventory; missing buys/sells are placed on the appropriate sides of the current reference. Resumes from a new revision with the same immutable parameters. |
| **Stop** | Enters `stopping` with `fence_target=stop`; same fence as pause, non-resumable outcome | Cancels all children; ends `stopped` with any remaining inventory/position retained in the strategy account. The grid cannot be resumed. |
| **Close** | Enters `stopping` with `fence_target=close`; same fence plus close worker | Cancels all children and closes the strategy's position/inventory. Ends `completed` only when the close is verified flat; if liquidity/risk gates prevent completion, stays `stopping` and exposes `close_status`/`blocked_reason`. |

Pause, stop and close are idempotent commands. Repeating an accepted command returns the current
state; a conflicting command (for example resume while stopping) returns `409 grid_state_conflict`.
A late fill arriving after the fence updates accounting and inventory but is forbidden from creating
a new child.

### 6.6 Closing positions and inventory

- **Spot:** sells the strategy's deliverable base inventory with bounded limit/IOC orders inside the
  configured exit slippage cap; fees are paid from the strategy account. If the book cannot absorb
  the inventory, the order is cancelled and retried according to the exit policy rather than
  underflowing.
- **Perp and delivery:** uses reduce-only orders so the grid can never flip the position during an
  exit. Market/IOC orders are allowed only inside the configured `exit_slippage_bps` and product
  price band; a stale/unhealthy mark or close-only gate blocks new close attempts except for
  reduce-only paths the product explicitly allows. The worker retries with bounded backoff and a
  deterministic close key until flat, collateral is insufficient, or the contract lifecycle
  prevents further trading.
- If liquidation, ADL or delivery settlement changes the position while `stopping`, the ledger
  re-reads the authoritative position and reduces the close quantity; it never sends a close larger
  than the remaining position.
- A close order's execution is not guaranteed. SL/TP and user close show `closing`, `blocked` or
  `completed` status; they never claim a flat position until the ledger position/inventory is zero.

### 6.7 Take-profit and stop-loss

TP and SL are included for all three products in V1. They are price triggers, not guaranteed exit
prices:

- **Spot:** evaluated on last-trade observations.
- **Perp/delivery:** evaluated on healthy mark observations.
- On trigger, the ledger records a deterministic decision with the observation source, observation
  epoch/sequence, price and grid revision, enters the fence, and starts a close (`close` semantics).
  The strategy does not reopen if the price retraces after the trigger. A trigger observed while a
  previous revision is stale is rejected; the latest accepted revision wins.
- A gap can execute the close worse than the trigger, and a closed/limit-down book can leave the
  strategy in `stopping`. The UI and API must distinguish `triggered` from `flat`.
- For derivatives, TP/SL trigger prices are validated against the instrument price band and current
  mark guards. Stop-loss cannot be set on the wrong side of the activation reference: long/neutral
  use TP above and SL below the reference, while short uses TP below and SL above. Neutral retains
  this upward-TP/downward-SL exit orientation; a later phase may add explicit direction fields.
- Many copied strategies may hit the same TP/SL price together. Each strategy is still validated
  and fenced independently, but decisions are deduplicated and processed in bounded risk-priority
  batches and close intents are batched per target without merging orders or positions across
  users. Close retries are bounded per mark/observation epoch with backoff, so a thin book or
  stale mark cannot create a per-tick retry storm. Pacing may delay execution; it never silently
  drops an accepted trigger or reopens a triggered grid. UI status distinguishes `triggered`,
  `closing`, `blocked` and `completed`.

### 6.8 Product lifecycle integration

- **Perp funding:** the strategy's isolated position settles funding through the existing ledger
  sweep. Funding reduces or increases strategy equity and may make the position liquidation-eligible;
  the grid does not pause merely because funding is charged, but the risk panel shows accrued and
  next funding.
- **Perp liquidation/ADL:** an existing liquidation/ADL decision operating on the strategy position
  fences child creation and moves the grid to `liquidated` when the position is fully closed; a
  partial risk reduction enters `stopping` with reason `risk_closed` until the authoritative
  residual position reaches a listed terminal outcome. Any residual collateral stays in the strategy
  account.
- **Delivery expiry:** `CloseOnly` blocks new risk-increasing child orders; the grid cancels
  working children and stops creating new ones. At `ExpiryHalt`, all children are cancelled/expired
  and the residual position proceeds to the existing delivery settlement. The strategy ends
  `expired` after settlement is recorded; it cannot reopen.
- **Spot market hours / close-only:** outside a regular session or when the replicated target gate
  is close-only, new child placement and risk-increasing replenishment are held or rejected by the
  ledger's replicated trading-session gate. Existing cancels and risk-reducing closes proceed where
  the product allows. The strategy cannot bypass the BFF's calendar gate by using the dispatcher.
- **Asset/delist/close-only:** operator close-only or delisting uses the same fence: no new grid
  risk; cancel all children; residual follows the product's existing settlement/withdrawal path.

### 6.9 Adding and taking funds while the grid is working

Both directions are V1 user commands executed as a **single atomic internal ledger transfer**
between the parent account and the strategy account in the owning product cell. They never create
an external deposit/withdrawal, never move funds between cells, and never change `revision`,
parameters, leverage, the ladder, child orders or the open position.

| Strategy state | Add funds (parent → strategy) | Take funds (strategy → parent) |
|---|---|---|
| `armed` | Rejected (`grid_state_conflict`); no funded account exists | Rejected (`grid_state_conflict`) |
| `active` | Allowed; risk-reducing buffer/collateral | Allowed up to `takeable` (§5.4.1) and product risk gates |
| `paused` | Allowed; may clear `halt_reason=risk_replenish_blocked` | Allowed up to `takeable` for residual inventory/position |
| `stopping` | Allowed (risk-reducing); never delays cancel/close | Rejected (`grid_state_conflict`) until the drain finishes |
| `stopped`, `completed`, `liquidated`, `expired` | Rejected (`grid_state_conflict`); terminal grid cannot be funded | Allowed for remaining free strategy balance (close-only management); existing parent withdrawal routes also work |
| `failed` | Rejected (`grid_state_conflict`) | Rejected; no funded account was created |

- **Add funds:** parent free balance must cover the exact asset amount; otherwise
  `grid_insufficient_funds` with nothing moved. Accepted assets are the strategy's product funding
  assets (spot base/quote, perp USDT, delivery base coin). Adding funds does **not** resize the
  ladder or create orders—structural changes remain a separate fenced edit. It is risk-reducing,
  so it remains available with a stale mark and during delivery `CloseOnly`; it is rejected once
  settlement has fixed the contract (`Settling`/`Settled`). If the strategy was paused with
  `halt_reason=risk_replenish_blocked` and the added collateral clears the block, the ledger clears
  that halt reason but never auto-resumes; the customer calls `resume` explicitly.
- **Take funds:** the requested amount must be exact-decimal, satisfy asset precision/minimum
  transfer rules, and not exceed `takeable`. Over-limit requests return
  `grid_insufficient_free_balance` with the current `free`, `reserved` and `takeable` values; no
  partial transfer occurs. Taking funds never debits holds, required margin, fee reserve or the
  replenishment envelope (§5.4.1). For perp/delivery, take requires a fresh healthy mark and a
  post-transfer health/margin check; stale/unhealthy mark returns `grid_mark_unavailable`. During
  delivery `CloseOnly`/`ExpiryHalt`, take is rejected while a residual position exists; when flat,
  free balance may be taken back. Spot market-hours/close-only does not block taking free balance
  above the reserve, because no new risk is created.
- **Atomicity and races:** transfers and fills are serialized by the Raft log. A fill committed
  before a take updates balances/holds first, so the take sees the post-fill reserve; a take
  committed before a fill leaves the full remaining envelope funded. A dispatcher outbox child
  whose hold is already committed is protected from withdrawal even before its engine bind resolves.
  Only if an exceptional later fill still breaches the envelope or margin (for example a fee
  rounding or gap) does the existing rejection rule apply: durable `pending_action` plus fence,
  never a dropped fill or a retry storm.
- **Idempotency and audit:** each transfer carries a unique `client_transfer_id`; retries return the
  original committed result. An optional `expected_revision` provides compare-and-swap protection
  against a stale UI without changing the strategy revision on success. Transfers appear in
  `GRID_UPDATE` events, the strategy transfer history and wallet transfer views, with `asset`,
  `amount`, direction, `client_transfer_id`, post-transfer balances/review state and ledger `seq`,
  recorded separately from trading PnL, fees and funding. Product policy caps cumulative funding,
  per-transfer size and transfer rate; these apply equally to parent→strategy and strategy→parent.

## 7. Risk controls and edge cases

### 7.1 Limits

All limits are enforced in ledger `apply` as well as in the BFF for fast feedback; BFF checks alone
are never authoritative.

| Limit | Scope | Behaviour |
|---|---|---|
| Active/armed grids per user and per symbol | Product cell policy | Create returns `409 grid_limit`; existing grids continue and can be stopped |
| Strategy concentration | Per symbol/cell by configuration fingerprint and trigger/TP/SL price bucket; counts `active + armed` | Replicated admission cap prevents copied/identical strategies from activating or exiting as an unbounded wave; create/arm over cap returns `409`/`429 grid_crowding_limit`. Copied configs are independent strategies under the same caps |
| System grid traffic | Per symbol/target/cell | Replicated token budget limits grid activation and new-risk child traffic. Over-budget replenishment becomes a durable pending action and fences the strategy; it is never dropped. Cancels, reduce-only exits, TP/SL/risk paths and manual orders retain reserved capacity |
| Child orders per grid and per user | Bounded by grid count, fill slices and per-user working-order cap | Rejected replenishment is recorded as a durable pending action, not dropped; the strategy fences new children, drains to `paused`, shows `order_limit_backlog` and does not claim active normal operation |
| Grid count / price band width / quantity / notional | Symbol and product policy | Rejected at preview/create; tick rounding cannot create duplicate/zero-width levels |
| Leverage | Instrument `max_leverage` and risk tier | Rejected or capped only if the request explicitly asks for a cap; never silently reduce user leverage |
| Active grid notional/open interest | Per user, symbol and product cell | Operator-configurable caps; affects new risk only, not cancels/closes |
| Live add/take transfers | Per transfer, per grid cumulative funding and per-user/cell rate | Exact-asset, `client_transfer_id`-idempotent; add respects parent free balance and cumulative caps (`grid_insufficient_funds`/`grid_limit`), take respects `takeable` and product health gates (`grid_insufficient_free_balance`/`grid_mark_unavailable`) |
| Rate/order count | Existing per-identity limits plus grid child and symbol-wide traffic budgets | Grid child orders count toward the user's order budget and a separate grid traffic class; a create request or copied strategy is never an unlimited order-count bypass, and grid waves cannot starve manual or risk orders |

### 7.2 Market and mark guards

- Spot stops/triggers require a live last-trade observation and respect spot market hours and the
  replicated close-only gate.
- Perp/delivery triggers, grid activation and replenishment that increase risk require a healthy,
  fresh mark and satisfy existing price-band, max-position/order, margin and close-only checks.
  Stale or unhealthy marks block new risk and show `grid_mark_unavailable`; cancels and permitted
  reduce-only closes remain available.
- When risk checks reject an automatic replenishment, the fill accounting still commits. The grid
  records a durable `pending_action` with the reason, enters `stopping` with `fence_target=pause`
  and `halt_reason=risk_replenish_blocked`, and cancels remaining children; once drained it is
  `paused` with new risk fenced. It must not silently lose the replenishment or retry blindly
  forever. The customer/operator can resume after the gate clears or stop/close.

### 7.3 Managed child orders

Child orders belong to the strategy, not directly to manual order entry:

- `GET` routes expose them with `strategy_id`, `grid_level`, `slice` and `managed: true`.
- Manual cancel/amend of a grid child through normal order routes returns
  `409 grid_managed_order` and points to the grid pause/stop/close endpoint. Mass-cancel routes skip
  grid children and report them as skipped unless a grid-scoped action is used.
- If an operator or engine event cancels a child outside the grid flow (for example an exchange
  maintenance action), the ledger detects the missing child during reconciliation, fences new
  children and records `child_missing` for review. It does not blindly recreate a cancelled child
  without operator/customer resume.
- A partial fill that later gets cancelled still has its filled slice replenished exactly once;
  the unfilled remainder produces no child.

### 7.4 Safe edit and trailing range (Phase 3)

These features are designed here so V1 data structures do not preclude them, but they are not
required for the first release:

- **Safe structural edit:** only from `paused`; the caller supplies `expected_revision` and new
  structural parameters. The ledger creates a new revision only after all children are terminal
  and no close order is working. It recomputes funding needs and atomically transfers any additional
  amount from the parent (or returns excess free balance). The edit is rejected if the strategy has
  an open position that violates the new mode/bounds. A running strategy is never silently mutated.
- **Trailing range:** after a price observation crosses the upper/lower band by at least one grid
  step, the observer submits a revisioned `ShiftGridRange` decision. The ledger shifts the level
  list by whole grid steps, cancels or reprices affected children through the outbox, preserves the
  strategy account and position, and fuses the shift with the stop/pause/liquidation fence. Shifts
  are bounded by `max_shifts` and never move a child across an active fence. Delivery grids may not
  trail past `last_trade_ts`.
- **Transfer-aware edit:** structural edit reuses the V1 live add/take rules (§6.9) in the same
  ledger entry: it transfers any additional required envelope from the parent, or returns excess
  `takeable` balance to the parent, after recomputing the reserve for the new parameters.

## 8. API and terminal surface

The grid API is served by the stateless order-system BFF, under the same authentication, user
scoping, exact-decimal JSON, error envelope and pagination conventions as
[`docs/API_REFERENCE.md`](../API_REFERENCE.md). Internal ledger/engine ports remain private.

### 8.1 Native REST routes

| Method/path | Purpose |
|---|---|
| `POST /api/v1/grids/preview` | Validate parameters and return levels, spacing, initial orders/position, required resources, margin/liquidation estimate, fee-aware profit/grid and warnings; no funds move |
| `POST /api/v1/grids` | Create/activate an immediate grid or arm a start-triggered grid; idempotent by `client_strategy_id`; returns `202` with strategy id/status URL (an asynchronous activation failure is visible on the strategy as `failed`) |
| `GET /api/v1/grids` | List the user's grids, filter by product/status/symbol, cursor-paginated newest-first |
| `GET /api/v1/grids/{id}` | Strategy detail: state, revision, params, account summary, inventory/position, margin/liquidation, PnL, trigger/stop status, blocked reason |
| `PATCH /api/v1/grids/{id}` | Update mutable risk fields on an armed/active strategy with `expected_revision`; omitted fields stay unchanged, explicit `null` clears, and the response is the updated grid after the ledger commits. Editing a paused strategy or the start trigger remains future work. |
| `POST /api/v1/grids/{id}/pause` · `/resume` · `/stop` · `/close` | Idempotent lifecycle commands with `client_command_id`; `close` accepts optional `exit_slippage_bps` within the product cap |
| `GET /api/v1/grids/{id}/orders` | Working and terminal managed children, filter by level/side/state, cursor-paginated; includes engine sequence/intent/error |
| `GET /api/v1/grids/{id}/fills` | Fill history with price, quantity, fee, fee asset, realized PnL, funding attribution and engine IDs |
| `GET /api/v1/grids/{id}/pnl` | Realized/unrealized/total PnL, fees, funding, matched grid cycles; transfers shown separately |
| `GET /api/v1/grids/{id}/levels` | Current ladder with each level's side, quantity, working/filled/cancelled/dormant state and last child |
| `GET /api/v1/grids/{id}/funds` | Per-asset `free`, `reserved`, `takeable`, add/take eligibility and any product/mark/lifecycle gate |
| `POST /api/v1/grids/{id}/add-funds` | Atomic parent→strategy transfer with `asset`, `amount`, `client_transfer_id` and optional `expected_revision`; returns post-transfer funds and `seq` |
| `POST /api/v1/grids/{id}/take-funds` | Atomic strategy→parent transfer with the same fields; rejected above `takeable` or when product risk/lifecycle gates block it |
| `GET /api/v1/grids/{id}/transfers` | Cursor-paginated transfer history (direction, asset, amount, id, state/`seq`), separate from trading PnL |

Strategy sub-accounts are also addressable in the existing wallet/product account surfaces for read
views, free-balance transfer, and close-only management after the grid reaches a terminal state;
active managed children, holds and required reserves remain protected.

Detail and list responses include `schema_version`, `strategy_id`, `status`, `revision`,
`product`, `symbol`, `mode`, `created_ts`, `updated_ts`, `seq` (ledger watermark), and a
`status_reason`/`error` when action is required. All mutating routes require the existing
`X-Demo-Action` CSRF guard in the lab and a production gateway identity; user-id headers are not an
authorization boundary.

### 8.2 Private stream

The spot MVP adds opt-in grid frames to the existing private desk socket (`grid=1`), using the
same listen key, socket limiter and bounded backfill style as order events, with its own grid
cursor:

- `GRID_SNAPSHOT` — bounded summary of the user's grids plus the replicated policy, grid target
  metadata and current alerts on connect or resync, with `gridSeq`/`cursor` and `ledgerSeq`.
- `GRID_UPDATE` — replacement grid view after a ledger change, with `strategyId`, `revision`,
  `seq`, a leading `kind`, the `changes` tags and the grid's complete current alert list. A
  removed strategy carries `grid: null`.
- `GRID_ALERT` — a changed alert for one strategy. The spot MVP emits `pending_action`,
  `close_blocked`, `drain`, `failed`, `risk_exit` and `dormant`. Derivative margin/liquidation,
  stale-mark and expiry-countdown alerts remain adapter work.

`grid_limit` bounds cursor replay. A client reconnects with `afterSeq`/`cursor`; a valid cursor
backfills retained frames, while too large a page, a cursor outside the retained window or an
expired watcher produces a lowercase `{"type":"resync"}` followed by a fresh `GRID_SNAPSHOT`.
The replay ring is process-local to a BFF replica, so a reconnect that lands on another replica
also resyncs safely.
Polling `GET /api/v1/grids` remains the fallback and slow reconciliation; the stream is not a
substitute for reading authoritative detail before a write.

### 8.3 Error model

Errors use the shared envelope (`code`, `msg`, `kind`, `retryable`, `retryAfterMs`, `data`). Grid
operation kinds include:

| Kind | HTTP | Meaning |
|---|---:|---|
| `grid_invalid` / `grid_precision` | 400 | Parameter, tick/step, level or mode violation |
| `grid_reference_out_of_range` | 400 | Reference/trigger outside band or tradeable lifecycle |
| `grid_insufficient_funds` | 400/409 | Parent cannot fund the computed envelope or an add-funds amount; nothing moved |
| `grid_insufficient_free_balance` | 409 | Take-funds exceeds `takeable` after child holds and required reserve; response includes `free`, `reserved`, `takeable` |
| `grid_mark_unavailable` | 400/503 | Stale/unhealthy mark or market data prevents risk evaluation |
| `grid_limit` | 409 | User/symbol/product grid or order cap reached |
| `grid_crowding_limit` | 409/429 | Strategy concentration or grid-traffic admission cap reached; retry later, reuse an existing strategy or choose different parameters |
| `grid_state_conflict` | 409 | Command conflicts with current state or `expected_revision` |
| `grid_managed_order` | 409 | Child order cannot be manually amended/cancelled |
| `grid_lifecycle_blocked` | 409 | Close-only, expiry, settlement, market-hours or delist gate forbids the action |
| `grid_not_found` | 404 | Unknown, not owned by caller, or pruned terminal history |

Ambiguous timeouts remain `504`/retryable; the caller retries with the same idempotency key and
reconciles the status URL, never with a new key for the same strategy.

### 8.4 Terminal requirements

- A Grid workspace per product with a create ticket: symbol, direction/mode, band, grid count/spacing,
  quantity, leverage (derivatives), reference/trigger, TP/SL, range action, and a preview showing
  the ladder, required funds, max position, liquidation price, fee-aware profit/grid and warnings.
- Active grid view: status/revision, ladder on the chart/table with managed orders, inventory or
  position, margin/equity/liquidation, realized/unrealized PnL split from fees/funding, working
  children and fill history.
- Lifecycle controls with explicit confirmations for pause, resume, stop (keeps position) and close
  (attempts flat); close/TP-SL never display “closed” until authoritative flat.
- Add-funds and take-funds controls on active/paused grids and residual-balance return on terminal
  grids, showing per-asset `free`, `reserved`, `takeable`, a preview of post-transfer reserve and
  any blocked reason, with explicit confirmation and the exact `client_transfer_id` retry flow.
- Strategy account view within Wallet showing parent vs each strategy sub-account and transfers;
  the grid terminal starts from the private `GRID_SNAPSHOT`, applies `GRID_UPDATE`/`GRID_ALERT`
  and uses scoped REST after writes/errors/reconciliation.
- Delivery view displays contract countdown/cutoff/settlement status and expiry warning; perp view
  displays funding, margin and mark freshness; spot view displays market-hours/close-only state.
- Responsive accessibility and exact decimal formatting consistent with the existing terminal.

## 9. Accounting, PnL and audit

- **Balances:** strategy balances/margin are subsets of the parent user's ledger balances. Total
  user equity = parent free + parent held + strategy free + strategy held + unrealized PnL (+
  funding accrual for perp), with no double counting.
- **Transfers:** parent→strategy and strategy→parent (including live transfers while `active` or
  `paused`) are idempotent internal ledger transfers with their own IDs; they are not external
  deposits/withdrawals and are not PnL. Taking funds cannot make a strategy account negative, debit
  child holds, or violate its `required_reserve` and product health gates.
- **Fees:** actual maker/taker fees, liquidation fees, settlement fees and funding are posted by the
  existing product ledger rules. Grid PnL reports gross spread, fees, funding, net realized,
  unrealized and total. Profit/grid is an estimate until fills settle; no estimated number is
  persisted as realized PnL.
- **Grid cycle attribution:** each opposite child carries a deterministic link to the source fill
  slice; realized PnL attributes to that cycle. Partial fills preserve their proportional link.
  Transfers, deposits, funding and external liquidation adjustments remain separate ledger lines.
- **Audit:** ledger history records create/arm/activate, trigger/TP/SL decisions with evidence,
  revisions, fenced stops, child order transitions, fills, close attempts, liquidation/expiry,
  funding attribution and transfers. Structured audit logs include `strategy_id`, `product`, `symbol`
  and `revision`; metrics use only low-cardinality product/target/state labels. Neither includes
  credentials or unnecessary personal data.

## 10. Operational and non-functional requirements

### 10.1 Availability and recovery

- Grid state, strategy accounts, holds and child intents are replicated in the product Raft group
  and survive leader change, voter restart and snapshot restore. No correctness property depends on
  a BFF or single worker staying alive.
- A fill is never lost or double-replenished across restarts. A stop/close command that was accepted
  before a crash resumes from `stopping`; it does not revert to `active`.
- The grid observer/trigger worker may run with replicas. Duplicate observations produce the same
  deterministic decision ID and at most one ledger transition; stale or conflicting decisions are
  rejected idempotently.
- BFF restarts lose only caches/connections. Private stream reconnect uses a cursor and `RESYNC`
  when backfill is unavailable.

### 10.2 Performance and capacity

The following are design budgets to be verified by benchmarks before a production release; they
are not claims about current measurements:

- A normal fill's grid advance must remain inside the existing ledger fill-apply path without an
  additional consensus write or network round trip. Its incremental cost must be measured against
  the pre-grid ledger p99 and stay within the cell's published apply budget.
- A trigger/TP/SL observation is evaluated off-ledger and produces at most one small ledger command
  per state transition; tick rates do not write to Raft unless a rule actually triggers.
- Read paths use bounded user/status/target indexes and paged child/fill reads; no operation scans
  all strategies or all orders in a cell. Strategy, child-order and terminal-history counts have
  configurable caps so a cell's snapshot and live heap budgets remain bounded.
- A strategy's order count equals the configured grid ladder plus bounded partial-fill slices; a
  runaway partial-fill stream is coalesced and capped, with backlog surfaced as an alert.
- Correlated traffic from copied configurations is bounded before it reaches the engine:
  `active + armed` concentration caps are enforced per configuration/trigger/TP-SL bucket,
  activation and new-risk child traffic share a per-symbol grid budget, and outbox dispatchers
  batch per target while reserving capacity for risk exits, cancels and manual orders. Normal
  grid replenishment adds no extra consensus round; excess new risk becomes a visible pending
  action and fences the grid rather than creating a retry or order storm.
- BFF/private-stream and observer load is bounded by shared per-target observation feeds, paged
  candidate lists, coalesced per-strategy updates and bounded socket queues; clients resync from a
  snapshot rather than polling each grid.

### 10.3 Security and compliance

- Production authentication/authorization runs at the gateway; the BFF's user-id header remains a
  lab-only trust mechanism and must not be exposed publicly. Every read/write is scoped to the
  authenticated owner, including strategy child orders, fills and strategy accounts.
- Grid creation and lifecycle operations respect the same compliance, trading-permission,
  jurisdiction, sanctions and market-suitability gates as manual trading. Leverage/margin grid
  availability is operator-policy controlled per product/symbol.
- The UI and API show clear risk disclosures: leverage can amplify losses, liquidation can occur,
  triggers are not guaranteed prices, funding can reduce equity, delivery contracts expire and
  settle, and past grid profit is not a promise of future returns.
- Operator/admin kill switches must be able to pause new grid creation and/or fence all active grids
  for a product/target without deleting orders or user funds. Audit every admin action.

### 10.4 Observability

Expose metrics by product/target and aggregate, without high-cardinality user labels:

- grids by state (`armed`, `active`, `paused`, `stopping`, terminal reasons), strategy accounts,
  child orders by state, pending replenishments/backlogs, trigger decisions accepted/rejected.
- ledger apply overhead, fill→replenish latency, cancel→terminal latency, trigger→decision latency,
  close attempt latency, stale-mark/market-hours blocks, retries, dispatcher/ingestor lag.
- congestion and concentration signals: activation/close burst sizes, per-configuration/trigger
  bucket active counts, grid queue depth/age by traffic class, replenishments fenced by admission,
  and coalesced stream updates. Alerts fire when bursts exceed budget or grid traffic consumes
  reserved manual/risk capacity.
- live transfer counters (`add`/`take`, rejected over-reserve/mark/lifecycle attempts) and current
  `takeable` balance gauges, without user labels; alert on repeated reserve breaches after a take.
- reconcile counters for late fills, child-missing events, unknown outcomes/quarantine, and stranded
  pending actions; alerts for any strategy stuck in `stopping` or a cell approaching strategy/order
  capacity. Existing `dispatcher`/`ingestor` metrics and logs remain the low-level source.

## 11. Acceptance criteria

A release is not complete until all of these are demonstrable through public API/terminal flows and
replicated-ledger tests:

| ID | Criterion |
|---|---|
| A1 | An immediate grid on an existing spot target (GBP/USD tick `0.00001`, lot `0.01`; SPYI/USD tick `0.01`, lot `1`) funds a strategy sub-account atomically with exact base/quote notionals, creates the correct levels/initial inventory using the target's symbol config and engine symbol id, fills a buy and creates exactly one sell at the adjacent level (once replenishment is wired), with fees and balances exact to the ledger. |
| A2 | An immediate perp grid supports `long`, `short` and `neutral` on one-way net positions; each strategy has independent margin, entry, liquidation price, funding and PnL; a strategy liquidation cannot touch another strategy or the parent. |
| A3 | An immediate delivery grid supports the same modes with inverse base-coin math, obeys `CloseOnly`/`ExpiryHalt`, cancels children at expiry and ends `expired` after settlement. |
| A4 | Partial fills replenish only the filled quantity; cancelling an unfilled remainder creates no child; replaying the fill after crash/leader change produces no duplicate child or accounting change. |
| A5 | Pause/stop/close set a durable fence before cancel/close; a fill racing the fence settles accounting but never creates a new child; `stopping` survives worker/ledger restarts and reaches only its target `paused`/`stopped`/`completed` outcome when orders/position are authoritative. |
| A6 | A trigger, TP or SL requires a fresh valid observation; a stale/unhealthy mark, closed market or close-only lifecycle blocks the action with the documented error and never sends a marketable order. |
| A7 | A spot grid cannot sell more base than owned under the symbol's fee policy; a perp/delivery grid cannot exceed its margin/position limit or flip a reduce-only close; rejected replenishment is durable and visible, not dropped. |
| A8 | Strategy accounts isolate funds/positions; parent and strategy views aggregate without double counting; transfers and PnL/fees/funding are separately attributable. |
| A9 | Manual amend/cancel or mass-cancel cannot silently alter a managed child; a missing externally cancelled child fences the grid and is surfaced for reconcile. |
| A10 | Public REST/private-stream pagination, idempotency, error kinds, terminal snapshot/patch and old-route compatibility behave as specified; existing product routes and ledger invariants are unchanged. |
| A11 | Restart/failover drills cover BFF, observer, dispatcher, ingestor, ledger voter/leader and engine, plus cross-cell D21 fills where configured; no lost funds, duplicate children or stuck terminal states remain. |
| A12 | Capacity, apply-latency, burst and read-page budgets are measured with a representative active-grid/load fixture and recorded in `docs/PERFORMANCE.md` before general availability. |
| A13 | Copied or near-identical strategies are bounded: simultaneous activation and mass TP/SL tests enforce `active + armed` concentration caps, batch/queue within grid traffic budgets, preserve reserved capacity for risk/cancel/manual orders, surface over-budget replenishments as durable pending actions without dropping fills, and show no retry storm on blocked closes. |
| A14 | While a grid is active (or paused), add-funds and take-funds are atomic, idempotent internal transfers: taking never debits child holds or the required reserve and obeys perp/delivery mark/health and delivery lifecycle gates; adding never changes the ladder or silently resumes a halted grid; transfers racing fills conserve parent + strategy assets with no unfunded replenishment or duplicate transfer. |

## 12. Delivery phases

| Phase | Scope | Exit gate |
|---|---|---|
| **0 — Design sign-off** | Resolve open decisions in the architecture document (§12), freeze grid math, funding envelope and product limits | ADR/decision record approved; public API shapes reviewed |
| **1 — Spot MVP** | Strategy sub-accounts, `grid-core`, spot ledger grid state/commands, live add/take funds, admission/concentration caps and traffic-class dispatch, BFF preview/create/list/pause/stop/close, terminal Grid page, observer trigger/TP/SL, feature flags and operator kill switches, GBP/USD and SPYI/USD demo/tests | A1, A4–A6, A8–A11, A13, A14 on existing spot targets; no regression in existing spot ledger/API |
| **2 — Derivatives** | Perp and delivery strategy accounts/positions and adapters, long/short/neutral, margin/liquidation/funding/expiry integration, live add/take funds with mark/health gates, account aggregation UI, risk caps | A2, A3, A6, A7, A10, A11, A14 for perpetual/delivery |
| **3 — Customer polish** | Safe revisioned edit, trailing up/down range, advanced preview/warnings, production capacity evidence | Phase 3 features tested against same failure/fence matrix; A12 complete |
| **Later / out of scope** | Backtesting/optimisation/AI, copy trading, multi-symbol/portfolio grids, cross-margin, exchange bot API clone | Separate product decision |

## 13. References

Exchange references are public product documentation accessed December 2026; they are informative
and may change. Internal links are authoritative for this repository.

### Internal

- [Architecture design](./GRID_TRADING_ARCHITECTURE.md)
- [Product API reference](../API_REFERENCE.md)
- [Spot ledger](../../ledger/README.md) · [Perp ledger](../../perp_ledger/README.md) ·
  [Delivery ledger](../../delivery_ledger/README.md)
- [Order types](../ORDER_TYPES_V11.md) · [Perp V1 contract](../perp/PERPETUAL_V1_CONTRACT.md) ·
  [Delivery design](../delivery/DELIVERY_FUTURES_DESIGN.md) · [Market hours](../KUBERNETES_CONTROL_PLANE.md)

### Exchange product/API documentation

- Binance: [What is Spot Grid Trading](https://www.binance.com/en/support/faq/what-is-spot-grid-trading-and-how-does-it-work-d5f441e8ab544a5b98241e00efb3a4ab),
  [Spot Grid parameters](https://www.binance.com/en-GB/support/faq/binance-spot-grid-trading-parameters-688ff6ff08734848915de76a07b953dd),
  [Trailing Up](https://www.binance.com/en/support/faq/detail/3d987afd7906495cb4d997eccb8515bf),
  [What is Futures Grid Trading](https://www.binance.com/en/support/faq/f4c453bab89648beb722aa26634120c3),
  [Long/Short Grid](https://www.binance.com/en/support/faq/904e47602a3941b99e960a31e152a986).
- OKX: [Spot Grid](https://www.okx.com/help/i-spot-grid),
  [Futures Grid](https://www.okx.com/help/ii-futures-grid),
  [Automating futures grid strategies](https://www.okx.com/help/how-do-i-automate-grid-trading-strategies-on-futures-grid-trading-bot),
  [Futures grid FAQ](https://www.okx.com/help/futures-grid-bot-faq),
  [API guide](https://www.okx.com/docs-v5/en/).
- Bybit: [Spot Grid introduction](https://www.bybit.com/en/help-center/article/Introduction-to-Spot-Grid-Bot),
  [Trailing Up](https://www.bybit.com/en/help-center/article/How-Trailing-Up-Works-in-Spot-Grid-Bot),
  [Futures Grid FAQ](https://www.bybit.com/en/help-center/article/FAQ-Futures-Grid-Bot),
  [Futures Grid introduction](https://www.bybit.com/en/help-center/article/Introduction-to-Futures-Grid-Bot),
  [Trailing Up/Down](https://www.bybit.com/en/help-center/article/How-Trailing-Up-and-Trailing-Down-Work-in-Futures-Grid-Bot).
- Bitget: [Grid Trading API](https://bitget.com/docs/catalog/trading/grid-trading),
  [Create Neutral Grid Bot](https://bitget.com/legacy-docs/uta/grid/Create-Neutral-Bot),
  [Futures Grid tutorial](https://www.bitget.com/support/articles/7018428619417-Futures-Grid-Trading-Tutorial).
- Gate: [Spot Grid user guide](https://www.gate.com/learn/course/spot-grid-trading-user-guide),
  [Futures Grid tutorial](https://www.gate.com/help/bots/futures-grid/36142/futures-grid-trading-tutorial),
  [Trailing Grid](https://www.gate.com/help/bots/futures-grid/45378/trailing-grid-explained),
  [Margin Grid](https://www.gate.com/help/bots/tutorial/36153/margin-grid-trading-tutorial).
