# Grid Trading Service — Architecture Design

| Field | Value |
|---|---|
| Status | **Proposed — for review and architecture debate** |
| Version | Draft 2026-12-30 |
| Scope | Spot, perpetual and delivery grid trading service on the current `matchengine-raft` platform |
| Functional contract | [Grid Trading Functional Specification](./GRID_TRADING_FUNCTIONAL_SPEC.md) |
| Baseline architecture | [Project structure](../PROJECT_STRUCTURE.md), [API reference](../API_REFERENCE.md), [ledger scale design](../LEDGER_SCALE_DESIGN.md) |

This document compares the viable architecture shapes, recommends one, and defines the data
ownership, state transitions, failure rules, product adapters, deployment and rollout needed to
implement the functional specification. It is deliberately written as a decision document: the
alternatives are not strawmen, and the open questions in §12 are the points to settle before code.

## 1. Decision summary

**Recommended architecture: product-ledger-native grid execution with isolated strategy
sub-accounts and a shared deterministic core.**

1. **The product ledger remains the authority for money, positions, orders and grid state.** Each of
   the spot, perpetual and delivery ledgers owns grid strategies for its own accounts, in the same
   Raft group and release train that already owns balances, holds, margin, positions and the order
   outbox. No new consensus group sits on the order path.
2. **Each grid owns an isolated strategy sub-account inside the parent user's ledger cell.** Parent
   ↔ strategy funding, live add/take transfers, holds, margin, fees, PnL and liquidation are atomic
   leaf-ledger operations. The engine still receives ordinary orders; the parent user remains the
   beneficial owner for STP.
3. **A pure, product-agnostic `grid-core` state machine computes plans and effects; product ledgers
   own adapters and schemas.** `grid-core` has no clock, network, RNG, storage or wire types. Spot,
   perp and delivery adapters compute budget/margin/close rules and translate effects into their
   own appended commands, intent/outbox records and product-specific gates.
4. **Normal operation is fill-driven inside ledger `apply`.** When the existing ingestor settles a
   child fill, the same Raft entry updates the strategy account and runs `grid-core::on_fill` to
   create the opposite child, its hold and its submit outbox record. No observer worker, timer or
   extra consensus round is needed to keep the ladder moving.
5. **A stateless `grid-observer` supplies only market-trigger decisions.** It watches public
   last-trade/mark observations for armed triggers, TP/SL, range exit and (Phase 3) trailing range.
   It submits small idempotent ledger commands carrying observation evidence and a deterministic
   decision id. The ledger validates the predicate and revision; it never reads a clock.
6. **Existing dispatchers and ingestors do the engine I/O.** Dispatchers remain the sole engine
   writers. Grid child intents are ordinary ledger intents with additive strategy metadata; a
   revision/fence rule prevents a stale submit from being dispatched after pause/stop/close.
7. **Existing per-product ledgers bump their own wire/snapshot versions.** Old voters are never
   mixed with new grid-aware voters; the engine and existing product APIs stay backwards compatible.
   Grid is rolled out spot → perpetual → delivery behind per-product capability flags.

### 1.1 Why this shape wins

| Requirement | How the recommendation satisfies it |
|---|---|
| No lost/duplicated child orders | Fill settlement and replenishment are one Raft entry; child keys and decisions are deterministic; existing outbox/ingestor idempotency is reused |
| Strategy isolation | Dedicated strategy account and position key in the owning product ledger; atomic parent↔strategy transfer; liquidation/stop affects only that account |
| Spot, perp and delivery | One deterministic plan/state core; three thin adapters for spot holds/fees, perp margin/funding/liquidation, delivery inverse/expiry/settlement |
| Current architecture fit | No new Raft group, no database on the order path, no clock in `apply`, engine remains balance- and strategy-agnostic, one symbol per engine |
| Failure recovery | Ledger is authoritative; BFF/observer are disposable; dispatchers/ingestors already recover unknown engine outcomes and event gaps |
| Extensible to edit/trailing | All mutations are revisioned commands and all triggers are observation decisions, so pause-edit-resume and trailing shifts can be added without changing the execution path |

## 2. Current architecture constraints

The design must fit these existing contracts rather than work around them:

| Constraint | Consequence for grid |
|---|---|
| The matching engine is balance-agnostic and holds no accounts, margin or strategy state | Grid funds, inventory, leverage, fees and strategy lifecycle cannot live in the engine |
| One symbol per engine process; spot, perp and delivery have separate engines/books/ledgers with independent wire/snapshot versions and release trains | A product-independent engine primitive or shared cross-product ledger would couple release trains; grid state must follow product state |
| Ledgers are separate OpenRaft groups with deterministic `apply`; no clock or network in `apply` | Triggers must arrive as recorded decisions with evidence; fills and replenishment must be derived from engine events |
| Spot, perp and delivery order entry is ledger-first: intent + hold + outbox, then dispatcher → engine, then ordered ingestor → settlement | Grid child orders should reuse the same path rather than creating a second engine writer or a second settlement path |
| Existing perp/delivery positions are keyed by `(user, instrument/contract)` with isolated margin | A grid that shares a user's position cannot be safely stopped, closed, attributed or liquidated independently; a strategy account/position key is needed |
| Existing spot balances are keyed by `(user, asset)` with per-order holds and a symbol fee policy | A grid needs isolated balances/fee reserve and deterministic sell sizing; fee policy cannot be assumed to be quote-only |
| Spot market-hours gate currently lives in the BFF; operator close-only gates are replicated | Grid dispatcher bypasses the BFF, so the replicated product gate/session state must cover grid child creation and activation |
| Perp/delivery mark is off-ledger; risk decisions carry `mark_epoch`/evidence and are validated at ledger apply | Grid trigger/TP/SL and risk-increasing replenishment must use the same mark epoch/evidence model and stale/unhealthy gates |
| Existing worker model: stateless workers with replicated leases or idempotent decisions; supervisor hosts per-cell children | Grid observer can follow the same model; no singleton correctness dependency |
| Strategy product schemas and snapshot layouts must remain local to each crate; `shared/` holds product-agnostic helpers only | A repository-level pure `grid-core` library is preferable to putting grid wire/snapshot types in `shared/` |

### 2.1 The two hard problems

Most grid proposals look reasonable until these two problems are made explicit:

1. **Funds versus strategy state.** If strategy state is in service A and funds/positions are in
   product ledger B, every fill, stop and liquidation is a cross-consensus saga. A crash between
   “record fill” and “reserve next order” can underfund a grid or duplicate a child. Keeping the
   strategy record and the funds it controls in the same Raft state machine removes the saga.
2. **Isolation versus existing user positions.** A grid that places ordinary orders on the user's
   existing perp/delivery position shares margin, entry price, reduce-only reservation and
   liquidation with manual trades and other grids. Two grids on the same symbol can close each
   other, and a stop of one grid cannot flatten its position without touching the other. The only
   sound fix is a separate account/position dimension per strategy—not a tagging convention.

The recommended design addresses both directly. The alternatives below either accept one of them
as a weakness or add a consensus group to coordinate them.

## 3. Architecture options for debate

### Option A — Stateless BFF bot service plus an external database

```text
BFF/Grid API ──► PostgreSQL/Redis (strategy state)
      │
      └── normal product REST / ledger intents ──► dispatcher ──► engine
```

A Grid BFF stores strategy definitions and child-order intents in a relational database. A worker
polls fills/balances from product APIs and places/cancels orders through existing ledger APIs.

**Strengths**

- No engine or ledger wire/snapshot change; fastest prototype.
- Flexible product logic and read models; easy backtesting/analytics and UI iteration.
- Horizontal scaling with ordinary database transactions and worker leases.

**Weaknesses**

- **Two authorities.** The ledger owns balances/holds/positions, the database owns strategy state.
  Between a fill being settled and the worker writing the next child, a crash, timeout or
  concurrent manual order can leave the grid underfunded or out of sync.
- **No atomic resource envelope.** Available funds are not ring-fenced for a grid unless every child
  order is already open; a failure between cancel and re-place can let another order spend the
  funds. Perp/delivery positions still share the user's position, so isolation is unsolved.
- **Retention/reconciliation.** The BFF must reconstruct child outcomes from bounded order/event
  retention and handle duplicate submission keys, partial fills, unknown engine outcomes and
  restarts in a second recovery model alongside the ledger's dispatcher/ingestor.
- **New availability dependency.** Correctness now depends on a database and grid worker being
  available even though the matching engine and ledger are healthy; the database becomes a de
  facto order-path authority.

**Verdict:** useful as a throwaway prototype or external user-side bot, not as the exchange
service's authoritative design.

### Option B — Dedicated Grid Ledger (new OpenRaft group)

```text
Grid API ──► Grid Ledger (strategies, plans, outboxes, accounts)
                 │  idempotent bridge / strategy sub-account commands
                 ├──► Spot ledger ──► spot dispatcher/engine
                 ├──► Perp ledger ──► perp dispatcher/engine
                 └──► Delivery ledger ──► delivery dispatcher/engine
```

A new `grid_ledger` Raft group owns strategy definitions, ladders, strategy accounts and an outbox.
It coordinates with the three product ledgers through idempotent transfer/order commands and
receives fill/bridge events back. It could run with user-range cells like the product ledgers.

**Strengths**

- One uniform strategy schema/runtime across products; strategy code can evolve separately from
  product ledgers (subject to bridge/wire compatibility).
- A dedicated cell can store many strategies and a rich history without growing product ledger
  snapshots or order-intent schemas.
- In a future cross-product account architecture, it could become the strategy/portfolio layer.

**Weaknesses**

- **Cross-Raft order path.** Every fill and replenishment becomes at least two replicated
  decisions: product ledger settles and emits event; grid ledger records fill and emits next
  order; product ledger reserves and writes outbox. A crash anywhere leaves a resumable saga to
  reconcile, with duplicate/funding/replay edge cases and distributed timers/leases.
- **Positions still belong to product ledgers.** Perp/delivery risk, margin, funding, liquidation
  and settlement are enforced by the product state machine. If the grid ledger merely orchestrates
  product positions, isolation is still missing; if it owns strategy positions/accounts, it must
  duplicate product accounting, risk math, liquidation/expiry and settlement—violating the
  separate product release trains.
- **Cross-cell routing and capacity.** Strategy accounts either live as extra product-ledger
  accounts (so the grid ledger is not authoritative for funds) or become new product cells whose
  fills must route through D21 router/postings and bridge transfers, adding latency and failure
  modes.
- **Two recovery models and two observability surfaces.** The new group needs voters, snapshots,
  workers, backup/restore, control-plane CRDs and compatibility gates, while the existing
  dispatchers/ingestors still own the engine path.

**Verdict:** strong for a future portfolio/strategy orchestration layer, but overbuilt and less
correct for V1 because the atomic unit—strategy state + funds/position—would be split across Raft
groups. Revisit only if strategies become cross-product portfolio entities with their own unified
margin/custody model.

### Option C — Product-ledger-native grid with strategy sub-accounts and shared `grid-core` (recommended)

```text
Grid API / terminal
      │ native /api/v1/grids
      ▼
order-system BFF (stateless; preview, auth, idempotent commands, read aggregation)
      │ gRPC
      ├──► Spot ledger cell: strategy accounts + grid state + intents/outbox
      ├──► Perp ledger cell: strategy accounts + strategy positions + grid state
      └──► Delivery ledger cell: strategy accounts + contract positions + grid state
                    │ existing outbox
                    ▼
          existing dispatcher (sole engine writer) ──► matching engine (one symbol)
                    │ ordered fills/lifecycle events
          existing ingestor ──► settlement + grid-core::on_fill in the SAME Raft entry
                                  └─► next child intent + hold + outbox

grid-observer worker (stateless, per target/cell) ── public last/mark observations
                    └──► idempotent trigger/TP/SL/range decision command to product ledger
```

**Strengths**

- **Atomic by construction.** Grid state, strategy account, holds, position and next child intent
  are in the same state machine and often in the same apply entry as the fill. There is no
  two-phase commit, distributed lock or second order-path authority.
- **Isolation is real.** Per-strategy accounts/positions are enforced by the same ledger code that
  owns margin, liquidation, funding, expiry and settlement. A grid stop can fence only its own
  children; liquidation can liquidate only its own position.
- **Reuses the proven order path.** Existing dispatchers, ingestors, outbox leases, deterministic
  submission keys, bind/amend reconciliation and cross-cell D21 posting rules continue to work.
  The engine remains unchanged and balance-agnostic.
- **Product semantics stay product-owned.** Spot/perp/delivery adapters enforce their own fees,
  margin tiers, mark guards, funding, expiry and market-hours gates. A shared pure `grid-core`
  prevents three copies of price/inventory/lifecycle logic without sharing wire/snapshot schemas.
- **Failure recovery is local.** A crash after fill settlement cannot lose the replenishment
  because the child intent/hold is committed with the fill. A crash before the engine write is
  recovered by the existing outbox; a crash after the engine write is recovered by existing
  bind/submission reconciliation.

**Costs**

- Three product ledgers add grid commands, indexes and strategy-aware account/position keys, each
  with its own wire/snapshot rollout. This is a coordination/release cost, not a new runtime
  dependency.
- Strategy positions increase position/account cardinality and snapshot size; per-user caps and
  terminal retention must be enforced, and the perp/delivery capacity budgets must be re-measured.
- The grid observer needs a credible market-data path and observation validation; lifecycle and
  risk gates must be present in replicated ledger state, not only in the BFF.
- Fenced stop/close ordering and managed-child protection require explicit dispatcher/BFF rules
  rather than inheriting them accidentally.

**Verdict:** recommended. It pays the schema cost where the atomicity and risk ownership already
live and avoids introducing a new consensus dependency on the trading path.

### Option D — Engine-native grid order groups

Add a parent/grid order type to `match_engine`; the matching engine maintains child levels,
replenishes on fills and cancels the group atomically inside the order book.

**Strengths**

- Very low fill-to-replenish latency; no off-engine trigger for fill-driven moves.
- The engine can represent “one child per level” and group cancel atomically in its own log.
- Existing matching engine replication gives durable group state with no ledger round trip.

**Weaknesses**

- **The engine has no accounts, holds, margin, fees, inventory or product lifecycle.** It cannot
  know whether a spot sell is funded, whether a perp order increases risk, what leverage/margin is
  reserved, whether a mark is healthy, how funding changes equity, when a delivery contract
  expires, or how cross-cell settlement works. Moving these into the engine would break its core
  invariant and duplicate three product ledgers.
- **Stop/close/TP/SL need account state.** A grid group in the book cannot flatten a perp strategy
  position across margin/liquidation/price bands or sell spot inventory it does not own.
- **Release-train coupling.** Every product engine and snapshot/wire version would change together;
  grid strategy changes would touch matching semantics and replay determinism for all products.
- **Cross-cell routing.** Engine-local groups still need per-user postings to settle fills across
  ledger cells; group state would need to be reconciled with cell ownership.

**Verdict:** reject. The engine should stay a deterministic single-symbol matcher. A future generic
batch-amend/cancel-group primitive could be considered only if measurements show outbox/dispatcher
overhead is the bottleneck; it does not replace ledger-owned grid state.

### 3.1 Comparison

| Criterion | A: BFF + DB | B: Grid ledger | C: Product-ledger native | D: Engine-native |
|---|---|---|---|---|
| Atomic strategy state + funds/position | No | No (unless duplicating product state) | **Yes** | No |
| Strategy isolation for perp/delivery | Requires sub-accounts | Product-dependent | **Yes** | No |
| No new consensus group on order path | Yes | **No** | **Yes** | N/A (engine is consensus) |
| Reuse of dispatcher/ingestor/recovery | Partial (second path) | Partial (bridge saga) | **Yes** | No (new engine state) |
| Product-specific risk/lifecycle correctness | Weak | Duplicated or delegated | **Owned by each ledger** | Weak |
| Release coupling | Low (API) | Medium (product bridge APIs) | **Per-product snapshot bump** | High (all engines) |
| Time to first vertical slice | Fast | Slow | Medium | Very slow |
| Operational surface | New DB/worker authority | New Raft group, CRDs, workers | **Existing services + observer/API** | New engine semantics |
| Long-term extensibility | Bounded by reconciliation | Good for portfolio strategies | **Good for single-product grids** | Narrow (book mechanics) |

### 3.2 Why not split strategy state into a separate service but reuse ledger holds?

This hybrid (Option B without owning funds) is tempting: the grid service stores plans and calls
product ledger “hold budget for grid / place child” commands. It still fails the crash test: a
fill can settle in the ledger before the grid service records the fill and asks for the next child,
or the grid service can crash after reading a fill and before reserving the next order. Product
ledger holds can prevent overspending, but they cannot decide which child the grid should create
next without strategy state, and they cannot make strategy state and funds atomic across two
consensus groups. At best it degrades to a sagas/lease system with an obligation to reconcile
duplicates; at worst it strands a funded strategy or silently stops replenishing. The recommended
Option C puts that decision in the same apply entry as the fill.

## 4. Recommended architecture (Option C)

### 4.1 Component ownership

| Component | Owns | Does not own |
|---|---|---|
| **Order-system BFF** (`order_system/`) | `/api/v1/grids/*` routing, authentication/ownership checks, preview calls, command translation, read aggregation, public grid error mapping, private stream projection | Strategy state, balances, holds, positions, child order authority |
| **Spot ledger** (`ledger/`) | Spot strategy accounts/balances/fee policy, grid state, child intents/outbox, fill settlement + grid advance, spot trading-session/close-only gate, spot reads/events | Engine writes, market trigger evaluation, perp/delivery state |
| **Perp ledger** (`perp_ledger/`) | Perp strategy accounts/collateral, strategy positions/margin/funding/liquidation eligibility, grid state, child intents/outbox, fill settlement + grid advance, mark/risk gates on commands | Engine writes, mark aggregation, trigger evaluation, spot/delivery state |
| **Delivery ledger** (`delivery_ledger/`) | Delivery strategy accounts/base margin, strategy contract positions, grid state, child intents/outbox, fill settlement + grid advance, close-only/expiry/settlement gates, grid reads/events | Engine writes, mark/settlement-window calculation, trigger evaluation |
| **Existing dispatchers** (`dispatcher`, `perp-dispatcher`, `delivery-dispatcher`) | Sole engine writers, outbox claims/leases, engine batch writes, bind/cancel/amend outcomes | Grid planning or market logic; they enforce the submitted child's grid revision/fence metadata |
| **Existing ingestors** (`ingestor`, `perp-ingestor`, `delivery-ingestor`) | Ordered engine event ingestion, settlement, atomic grid advance hook through `grid-core` | Choosing grid levels independently; replay/accounting rules stay ledger-owned |
| **`grid-observer`** (new stateless worker) | Watching last/mark observations, evaluating armed triggers/TP/SL/range/trailing predicates, submitting deterministic evidence-bearing commands | Funds, child-order creation, authoritative predicate acceptance |
| **`grid-core`** (new pure library) | Price-level arithmetic, plan generation, inventory/position bounds, deterministic child keys, fill/decision effect generation, state-machine transitions | Product fees/margin math, I/O, clocks, storage, product wire/snapshot schemas |
| **Matching engine** | Matching and event ordering of ordinary child orders | Balances, margin, grid group state, triggers, liquidation, expiry, market hours |
| **Control plane** | Per-product ledger/API/observer config, limits, feature flags, rollout/readiness, rendering | Ledger apply semantics or manual per-strategy trading operations |

### 4.2 Strategy sub-accounts

The key isolation primitive is an **account reference** inside the user's product ledger cell:

```text
AccountRef {
    owner_user_id: UserId,       // parent identity used for auth, STP and readability
    strategy_id: Option<StrategyId> // None = legacy user account; Some = grid strategy account
}
```

`AccountRef` is local to one product ledger. The strategy id is allocated by that ledger when a
grid is created and packed into the same cell as `owner_user_id`; user-range sharding therefore
still routes every strategy account by its owner, and no strategy creates a new shard or cross-cell
transfer for its own funding.

#### 4.2.1 State-key changes

- **Spot:** account balances and holds are keyed by `(AccountRef, asset)` instead of `(UserId, asset)`.
  The parent user's account view sums the parent account and all of its strategy accounts. Fees are
  posted per strategy account using the existing symbol fee policy.
- **Perp:** collateral account rows are keyed by `(AccountRef, asset)`; positions, holds, risk index
  entries, conditional/close records and PnL are keyed by `(AccountRef, instrument)`. Existing
  `(UserId, InstrumentId)` indexes gain the account reference so risk/liquidation scans visit
  strategy positions independently. Isolated margin, funding and liquidation apply to the strategy
  position only.
- **Delivery:** collateral/margin and positions are keyed by `(AccountRef, ContractId)` with the
  same isolation; settlement pages over strategy positions in deterministic account order just as
  they do user positions, and settlement history records the strategy account.
- **Orders/intents:** each `OrderIntent` records its `AccountRef` (parent/strategy) and optional grid
  child metadata. The engine order carries the parent `owner_id` for STP and ordinary order shape;
  the ledger maps engine `(target, sequence)` back to the intent/account.
- **Parent views:** existing `/api/v1/assets`, `/api/v1/perp/account`, `/api/v1/wallet/transfers` and
  order/trade history keep their contracts and include aggregated strategy balances/positions/orders
  with additive strategy attribution. Per-strategy views are served by the grid APIs. Withdrawals,
  deposits and external bridges operate on the parent account only; moving funds to/from a strategy
  is an internal leaf-ledger transfer.

#### 4.2.2 Funding, live transfers and withdrawal invariants

- `TransferStrategyFund` (`Add` or `Take`) is a single leaf-ledger command with
  `client_transfer_id`; one entry debits one `AccountRef` and credits the other. There is no
  external bridge async step for parent↔strategy, and activation uses the same transfer primitive
  inside its own entry.
- Total user assets are conserved across parent + strategy accounts at every committed entry; a
  snapshot/restore/replay computes the same aggregates.
- **Live transfers are V1 for `active` and `paused` strategies.** Add is allowed while `active`,
  `paused` or `stopping` and during delivery `CloseOnly` (risk-reducing), but not after settlement
  or in terminal states. Take is allowed while `active`, `paused` and in terminal states for
  residual free balance, but blocked in `armed`/`failed`/`stopping` and during delivery
  `CloseOnly`/`ExpiryHalt` with a non-zero position. Both directions reject `armed` and `failed`.
- **`required_reserve` is derived, not copied state.** The adapter computes it from the committed
  ladder envelope for remaining levels (excluding holds already in the Held bucket), remaining
  fee reserve, and (for derivatives) margin for the current position plus worst-case adverse fill
  of remaining ladder children plus `min_health_buffer`, using the fresh healthy mark recorded in
  the ledger. `takeable = max(0, free_balance − required_reserve)`, where `free_balance` is the
  Available bucket; holds are not subtracted twice. A take can only debit `takeable` and must
  pass the product's post-transfer health check; it never debits holds, margin or the replenishment
  envelope. Taking funds therefore cannot turn a normally oscillating grid into an unfunded grid.
- Add is risk-reducing and does not depend on a fresh mark; it never resizes the ladder, creates
  children or changes `revision`. If it clears `halt_reason=risk_replenish_blocked`, the ledger
  clears the reason but never auto-resumes a `paused` grid. Take for perp/delivery requires a fresh
  healthy mark (`grid_mark_unavailable` otherwise) and is a risk-increasing command subject to the
  same gates as other new risk.
- Transfers and fills are serialized by Raft: a fill committed before a take updates holds/reserve
  first; a take committed before a fill leaves the full remaining envelope intact. An outbox child
  with a committed hold is protected even before its engine bind resolves.
- Parent deposits funded the strategy, but external withdrawals and bridges see only the parent
  bucket. Moving funds to/from a strategy changes parent free balance; aggregate wallet equity
  across parent plus strategy accounts is unchanged.
- A strategy account cannot be deleted while it has a position, hold, open child or pending outbox
  record. Terminal strategy history is pruned independently of account deletion rules. A terminal
  strategy account with residual position/inventory remains a visible wallet sub-account for
  close-only management and free-balance transfer.

#### 4.2.3 Sharding, cross-cell fills and migration

- Accounts are packed into the owner user's existing product cell. Existing D21 router/postings
  for cross-cell fills continue to apply: if a strategy order's counterparty is in another cell, the
  owner's cell applies its own strategy posting; the other cell sees an ordinary counterparty
  posting. Both are idempotent by engine fill identity.
- User-range migration (`LEDGER_USER_SHARDING_DESIGN.md`) must include strategy accounts, positions,
  grid state and child intent mappings in the user's exported range. A strategy never spans cells;
  the cell-map epoch covers its owner.
- Per-cell indexes must be revised: `user_positions`/`instrument_positions` and liquidation ladders
  now include strategy account references. Capacity limits (positions/accounts per cell) account
  for strategy positions explicitly; a strategy is not hidden capacity.

#### 4.2.4 Why a strategy account instead of reusing the user account?

Reusing the parent account would let a manual trade or second grid consume margin/holds reserved for
the first, make reduce-only close volumes interfere, make stop/PnL attribution ambiguous, and let
liquidation close the wrong strategy. Guarding that with tags and per-strategy reservations would
reimplement account isolation inside every product risk path. A real account/position dimension is
simpler to validate, test and explain, and it matches how the existing ledgers already separate
user accounts, holds and isolated perp/delivery positions.

### 4.3 `grid-core`: pure deterministic strategy machine

`grid-core` is a pure Rust library (repository-level crate; not a product wire/snapshot schema and
not in `shared/`'s network/service crates). It accepts a normalized product rule set and parameters
and returns plans/effects. It never reads a clock, RNG, filesystem, network or ledger state.

```rust
// Illustrative interface; exact types live with the implementation and are versioned by grid_semantics.
pub struct PlanInput {
    pub params: GridParams,        // band, count, spacing, mode, quantity, ref/trigger, TP/SL
    pub rules: ProductRules,       // tick/step/min-notional, sign constraints, fee policy facts
    pub reference: PriceObservation,
    pub account_state: StrategySnapshot,
}

pub enum Effect {
    TransferFromOwner { asset: AssetId, amount: Fixed, key: TransferKey },
    TransferToOwner { asset: AssetId, amount: Fixed, key: TransferKey },
    OpenChild { key: ChildKey, level: u32, side: Side, qty: Fixed, price: Fixed,
                reduce_only: bool, post_only: bool, source_fill: Option<FillKey> },
    CancelChild { intent_id: IntentId },
    SetStatus { status: GridStatus, reason: StopReason },
    ScheduleClose { key: CloseKey, max_qty: Fixed, slippage_bps: u32 },
    RecordPending { kind: PendingKind, reason: RejectReason },
    Emit { event: GridEvent },
}

pub fn plan(input: &PlanInput) -> Result<Plan, GridError>;
pub fn on_fill(state: &GridState, fill: &GridFill, rules: &ProductRules)
    -> Result<Vec<Effect>, GridError>;
pub fn on_child_terminal(state: &GridState, child: &ChildOutcome)
    -> Result<Vec<Effect>, GridError>;
pub fn on_observation(state: &GridState, obs: &ObservationDecision)
    -> Result<Vec<Effect>, GridError>;
pub fn on_transfer(state: &GridState, transfer: &FundsTransfer, rules: &ProductRules)
    -> Result<Vec<Effect>, GridError>;
pub fn required_reserve(state: &GridState, account: &StrategySnapshot, rules: &ProductRules)
    -> Result<ReserveByAsset, GridError>;
```

**Responsibilities**

- Exact tick-exact arithmetic/geometric level generation and validation (no duplicate levels;
  overflow/rounding rejected, never wrapped).
- Initial side/level placement, mode bounds, deterministic level keys and partial-fill slice keys.
- Inventory/position transitions, ladder exhaustion, range handling, pause/resume/stop/close fence
  semantics and TP/SL decision transitions.
- Deterministic child keys derived from committed identifiers:
  `grid:<strategy_id>:r<revision>:l<level>:s<side>:f<source_fill_or_plan_seq>`.
- Effect lists that adapters apply atomically; the core does not calculate product margin/fees/
  settlement itself beyond consuming the adapter-provided constraints/budget facts.

**Versioning:** the persisted strategy records `grid_semantics_version` (initially `grid-v1`). A
ledger release keeps the old transition code for every supported version; new semantics are
additive or require an explicit strategy migration. Product adapters own their wire/snapshot
encoding and must not serialize `grid-core` types directly, so a `grid-core` refactor cannot
silently change a snapshot format.

**Product adapters** (one per ledger) own:

- resource envelope/funding calculation (spot inventory+quote+fee; perp isolated margin+fee;
  delivery inverse margin+fee);
- translating effects to local `LedgerCommand` variants, account/hold updates, order intents and
  outbox records;
- product gates before mutation (mark health/price band/margin/position caps/close-only/market
  session/expiry);
- child order construction (engine order shape, reduce-only/post-only flags, beneficial owner STP
  id, fee rates pinned to ledger rules) and error/blocked-state mapping;
- read/view projection and public error reasons.

### 4.4 State model

Each product ledger persists only what is needed for deterministic recovery and bounded reads:

```text
GridStrategy {
    strategy_id, owner_user_id, account_ref,
    product, symbol/target/contract, grid_semantics_version,
    state: armed | active | paused | stopping | stopped | completed | liquidated | expired | failed,
    fence_target: none | pause | stop | close, // meaningful while state == stopping
    halt_reason: none | risk_replenish_blocked | order_limit_backlog | child_missing | ...,
    revision: u64,                       // every risk/structural change and fence increments
    params: immutable GridParams,        // band, count, spacing, mode, qty, leverage, initial pos
    risk: GridRisk { tp, sl, range_action, exit_slippage_bps, trigger },
    account: StrategyAccountSummary,     // assets/margin/position/inventory aggregates
    ladder: GridProgress {               // per-level/order-slice aggregate, not a duplicate order book
        working_children, filled_qty, cancelled_qty, pending_actions,
        range_state, last_fill_seq, ...
    },
    decision_watermark / last_trigger_epoch,
    created_seq, updated_seq, terminal_seq, stop_reason,
    retention_class,
}
```

- **Child orders are not duplicated inside the grid record.** Authoritative child state lives in
  the ledger's existing `OrderIntent`/outbox tables, extended with `GridChildRef { strategy_id,
  revision, level, side, slice, source_fill }`. Grid indexes/aggregates reference intent ids and
  are updated in the same apply entry. This avoids two order-state stores that can drift.
- **Persisted indexes** are added for bounded reads and scans: grids by owner (list/newest),
  by target/target-status (observer candidates), by state/status (reconciliation/metrics), and
  child intent lookup by engine sequence is already provided by the ledger's binding index. The
  observer candidate query is paged and cursor-based; it never scans all grids per market tick.
- **Account records** hold balances/holds/margin/position as described in §4.2; grid summary
  fields—including `required_reserve` and `takeable`—are derived from those authoritative records
  and committed ladder state at apply/read time, not independently mutable copies. Transfer history
  is appended to the existing ledger transfer log with `client_transfer_id` and `strategy_id`.
- **Retention:** terminal grids and their metadata are bounded per user/cell (operator-configured
  count/age), in the same spirit as terminal order intent retention. A grid with any non-terminal
  child, hold, position or pending transfer is never pruned. Long-term history/analytics belongs
  to a future asynchronous projector, not ledger state.
- **Capacity:** a typical active strategy adds one grid record, its plan/level aggregates and up to
  `grid_count` child intents/outbox records (plus bounded partial-fill slices). The more important
  cost is strategy accounts/positions in perp/delivery (each becomes an extra position row/index
  entry). The per-product capacity budgets need explicit strategy headroom and caps before enabling
  the feature; see §10.

### 4.5 Wire commands and reads (per product, additive)

Each product ledger appends its own command variants and bumps its own wire/snapshot version; field
names and encodings follow that crate's existing postcard schema conventions. The semantic command
set is common:

| Command | Effect |
|---|---|
| `CreateGrid` | Validate params/mode/limits, allocate `strategy_id` and strategy account; immediate grids fund and activate atomically; triggered grids create an `armed` record with no funds moved and no child orders |
| `ActivateGrid` (or inside `ApplyGridObservation`) | With an accepted reference/observation, compute plan, transfer required funds parent→strategy, create strategy account records and initial children + holds + outbox in one entry; on validation/funding failure commit `failed` with no transfer/children |
| `UpdateGridRisk` | Revisioned TP/SL/range-action change while armed/active, or start-trigger change while armed; validates product constraints and records new revision |
| `FenceGrid` (`pause`/`stop`/`close`) | Set `stopping`, `fence_target` and revision in one entry, mark children cancel-requested, append cancel outbox, optionally schedule close; an armed cancel transitions directly to `stopped` because no children/funds exist |
| `ResumeGrid` | Only from a safe `paused` state; reconcile children and rebuild non-marketable ladder entries with a new revision |
| `ApplyGridObservation` | Evidence-bearing trigger/TP/SL/range/trailing decision; deterministic id; validate revision/epoch/source/predicate and apply effects |
| `TransferStrategyFund` (V1, `Add` / `Take`) | Idempotent parent↔strategy transfer with `client_transfer_id` and optional `expected_revision`; validates state, asset/precision, cumulative caps, `required_reserve` and product risk/lifecycle gates in one entry; emits transfer event; never mutates ladder/params/`revision` |
| `ReconcileGridChild` (internal/worker) | Reconcile externally missing/cancelled child or ambiguous engine outcome; never silently re-create without policy |

Reads (product-local, paged, bounded): `GetGrid`, `ListGrids`, `GetGridOrders`, `GetGridFills`,
`GetGridPnl`, `GetGridFunds` (`free`/`reserved`/`takeable` + gates), `GetGridTransfers`,
`GetStrategyAccount`, `GridDecisionCandidates`. Aggregate order fills/history can reuse the
existing trade/order history queries with a strategy-account filter. All responses carry
`schema_version` and a ledger `seq` watermark so BFF/stream cursors are safe.

**Compatibility:** adding commands is append-only within each product's schema policy; snapshot
readers follow each crate's existing compatibility rule (reject older or load older with defaults
as currently documented for that product). Grid state cannot be enabled on a group until every
voter runs a grid-aware binary; a capability/feature flag flips after the all-voter upgrade. No
engine wire change is required because child orders are ordinary engine orders.

## 5. Execution flows

### 5.1 Create, arm and activate

```text
Client → BFF POST /api/v1/grids
  BFF validates auth + syntax; calls product ledger preview/read specs; returns preview on request
  BFF translates to CreateGrid { idempotency_key, params, risk, reference? }
        │
        ▼ product ledger leader appends one entry
  validate symbol/account/limits/precision/mode/bounds
  allocate strategy_id + strategy account
  if immediate (reference supplied):
      grid-core::plan(params, reference, product rules)
      debit parent / credit strategy for required envelope (single entry)
      create initial child intents + holds + outbox
      state = active
  else (start_trigger supplied):
      state = armed, no funds moved, no children
  append grid event + return 202/status/seq
        │
        ├── immediate: existing dispatcher claims child outbox → engine → ingestor
        └── trigger: grid-observer submits ApplyGridObservation(trigger)
                    → ledger validates & atomically funds + activates as above
```

Why triggered activation funds at activation: the final activation reference is the first accepted
observation at/after the trigger, so the exact grid levels, inventory and envelope are not known at
creation. The ledger revalidates parent funds and computes the full envelope in the activation
entry; failure is terminal with no child order sent and no partial transfer. The preview and API
show both the trigger estimate and the maximum policy envelope so a customer is not surprised.

Idempotency: `client_strategy_id` identifies the create command for the user; an identical retry
returns the existing strategy, a changed payload returns `duplicate_client_key`. `CreateGrid` is a
single Raft entry, so a committed strategy is always either armed with no funds/orders or active
with fully funded, internally consistent children; there is no partially funded state visible.

### 5.2 Fill settlement and replenishment (normal path)

```text
engine event page
  → product ingestor resolves target/engine sequence → child intent/strategy account
  → one ledger apply entry:
      existing fill validation + settlement (balances/margin/fees/PnL/funding)
      update child intent filled/terminal status
      grid-core::on_fill(strategy, fill)
        → if fenced: record accounting only, no child effect
        → else: opposite child effect at adjacent level for filled slice
      product adapter validates/creates hold + child intent + submit outbox atomically
      append grid update event for BFF/private stream
  → existing outbox dispatcher claims child submit by lease
  → engine write with deterministic submission/intent key
  → bind/reject/cancel response updates ledger as today
```

Detailed rules:

- **One entry or none.** The fill's settlement and its replenishment effect commit in one product
  ledger entry. A failure that prevents settlement blocks ingestion as today (cursor does not
  advance); a settlement that commits has already created the child hold/intent or recorded why it
  could not. There is no window where the fill is settled but the corrective action is lost.
- **Partial fills** use the fill event identity `(engine_id, log_index, ordinal)` or product
  `FillKey` to derive a deterministic slice key. Each filled slice creates at most one opposite
  child; repeated ingestion of the same fill is a no-op. The source child's remaining quantity stays
  working until filled/cancelled.
- **Rung boundaries:** a buy at level `N` creates no sell above; a sell at level `1` creates no buy
  below. The resulting inventory/position stays inside the funded envelope. Range actions are
  evaluated on observations; a boundary fill does not by itself invent an out-of-band level.
- **Rejected replenishment:** if a product gate or hold calculation rejects the child (for example
  mark unhealthy/price band/position cap/order limit after a gap or a fee-policy edge), the fill
  still settles but the strategy enters `stopping` with `fence_target=pause` and
  `halt_reason=risk_replenish_blocked` (or `order_limit_backlog`) plus a durable `pending_action`
  describing the level/side/qty/reason. Existing working children are fenced and cancelled; the
  strategy reaches `paused` after drain. The action is visible/queryable and is retried only by an
  explicit resume/recovery decision after the gate clears; it is never silently dropped or blindly
  retried.
- **Existing bind race:** fills can arrive before the dispatcher's bind entry. The existing ingestor
  retry grace and binding resolution apply before settlement; the grid hook runs only after the
  child intent and sequence are resolved. If the existing process blocks/close-onlys a target for
  an unresolved fill, grid observation/replenishment is fenced for the affected target in the same
  way; no grid-specific bypass is added.
- **Post-only rejection:** if the engine rejects a new child because it would cross, the bind
  outcome marks that rung dormant. The next accepted observation/reconciliation pass may re-evaluate
  the side from the current reference; the child is never converted into a taker order.

### 5.3 Fence, pause, stop and close

```text
Client/decision → FenceGrid { pause|stop|close, expected_revision, command_id }
  → single ledger entry:
      if state == armed (no children/funds): state = stopped, reason=cancelled_before_trigger; done
      increment revision; set state=stopping, fence_target=pause|stop|close
      set no_new_children fence
      mark all working child intents cancel_requested
      append cancel outbox records for bound children
      fence unbound/pending submits (dispatcher must not send them)
      if close requested: create/queue close intent per product rules
  → dispatcher processes in ledger order:
      - pending submit with fenced revision → finish as fenced/cancelled, no engine write
      - bound working child → engine cancel, bind cancel outcome
      - in-flight submit/amend → resolve existing outcome, then cancel if still live
  → ingestor applies fill/cancel/lifecycle events:
      - fills settle accounting; fence forbids new children
      - close order reduces position; if still non-zero, schedule next bounded attempt
  → drain outcome once all children are terminal and outbox has no live action:
      - fence_target=pause → paused (position/inventory retained)
      - fence_target=stop → stopped (position/inventory retained)
      - fence_target=close → completed only when the authoritative position/inventory is zero;
        otherwise remain stopping with close_status/blocked_reason until close or stop policy wins
```

**Dispatcher rule.** The existing dispatcher must check the grid revision/fence before writing a
new child submit to the engine. If a submit was already sent before the fence committed, normal
bind/submission-key reconciliation identifies it and the cancel outbox record cancels it. A batch
write must not reorder a cancelled/fenced child ahead of or behind a stop in a way that resurrects
it; per-grid outbox entries carry their revision and the dispatcher drops any submit whose
strategy revision is fenced. This is a small addition to the existing outbox claim path, not a new
writer.

**Close ordering.** Close is a fenced reduce-only plan, not a fire-and-forget market order. The
ledger creates the close intent only after/with the fence, using the authoritative strategy
position/inventory at that apply point. If a late fill changes the position before the close order
reaches the engine, the close quantity is recomputed/amended within product limits before dispatch
where possible, or the next close attempt is scheduled after the in-flight close terminates. The
adapter never sends a reduce-only quantity larger than the current position; spot close only sells
owned base. If blocked by stale mark/close-only/no liquidity, `stopping` remains with an explicit
blocked reason, and the observer/recovery decision can retry after the gate clears.

**External child cancellation/amend.** Normal order routes detect `grid_child` metadata and reject
manual mutation with `grid_managed_order`; mass-cancel skips managed children. If an engine/operator
event cancels or changes a child outside the grid path, the ingestor updates the child and records
`child_missing`; the grid fences new children, enters `stopping` with `fence_target=pause` and
`halt_reason=child_missing`, and drains to `paused` for reconciliation rather than silently
replaying a child the operator intentionally cancelled.

### 5.4 Market observations and the `grid-observer`

`grid-observer` is a stateless worker per product/target (deployable under existing worker
supervisors or a small Deployment). It does not place or cancel engine orders directly.

1. Select candidate grids using a paged ledger read: armed triggers, active TP/SL/range checks and
   (Phase 3) trailing candidates for the target. Refresh on a bounded interval and on new grid
   events; pages are bounded so a tick never scans the whole cell.
2. Read the product observation source:
   - spot: last trade with trade/sequence identity and market-hours/session status;
   - perp/delivery: the same healthy mark/mark-epoch view used by existing mark/conditional risk,
     including source quorum, age, deviation and price guards.
3. Evaluate pure predicates locally (`grid-core` helpers). On a transition that crosses a rule,
   submit `ApplyGridObservation { strategy_id, expected_revision, kind, price, source,
   source_epoch, evidence, decision_id }`.
4. Ledger apply validates: strategy exists/owned/target match; revision matches; status allows the
   decision; source/epoch is monotonic and not already decided; the recorded price actually
   satisfies the trigger/TP/SL/range predicate; product lifecycle/mark gate allows the action. It
   then applies the effects atomically. Duplicate decisions are idempotent; stale/conflicting ones
   return a typed rejection without mutation.
5. Multiple observer replicas may publish the same decision id. One entry wins; others observe the
   accepted decision/state. No singleton lease is required for correctness. A read-lease may be
   used later to reduce duplicate work, but correctness never depends on it.

**No clock in apply.** The observer enforces observation freshness/age before submitting, exactly
as existing mark-conditionals do; the ledger validates the observation identity/epoch, monotonicity
and predicate against the recorded observation. The ledger does not call `now()`. An optional
coarse checkpoint/watermark command can advance a source epoch/health for restart-based reads,
mirroring the existing perp mark design.

**Lifecycle gates.** The product ledger remains the authority for whether a trigger/close action
is allowed: spot market-hours/close-only replicated gate, perp/delivery mark health and price band,
and delivery `CloseOnly`/`ExpiryHalt`/`Settling`. The observer is allowed to submit; the ledger is
what accepts or rejects with a typed reason. This prevents a stale/disconnected observer from
bypassing lifecycles and also lets dispatchers/fill hooks reject child creation outside sessions.

### 5.5 Product lifecycle and forced exits

- **Perp funding:** the existing funding sweep operates on the strategy account/position like any
  other isolated account. There is no grid-specific funding calculation. A sweep can change
  strategy equity/margin; if it makes the position liquidation-eligible, existing liquidation
  proceeds against the strategy position.
- **Perp/delivery liquidation or ADL:** when the product ledger records a liquidation/ADL/risk
  closure for a strategy account, the same ledger entry fences the grid (no new children) and
  appends cancels for remaining children. If the position is fully closed, the grid becomes
  `liquidated` after children drain; partial risk reduction records the authoritative position and
  lets a fenced `stopping`/close path continue. A liquidation of one strategy never touches parent
  or sibling strategy accounts.
- **Delivery expiry:** `CloseOnly` makes new risk-increasing child creation fail in product apply;
  the grid adapter fences and cancels children and stops creating new ones. At `ExpiryHalt`,
  working children are expire/cancel-processed. The existing expiry worker settles the residual
  strategy contract position in deterministic account order; settlement events mark the grid
  `expired` after its children are terminal. No grid state is required by the expiry worker to
  calculate settlement—only the account positions it already reads/pages.
- **Spot market hours/close-only:** the product ledger must expose a replicated session/target
  trading gate to grid apply (the BFF calendar gate is not enough because the dispatcher bypasses
  the BFF). The existing LiveContract/operator calendar is projected to ledger target state or a
  session-epoch decision from the trusted market-hours worker; grid activation and replenishment
  consult that gate before creating children. Outside regular sessions risk-increasing children are
  held as a bounded pending action or fenced per policy; cancels and product-allowed closes proceed.
  The architecture does not read a wall clock in apply.
- **Operator kill switches:** a product-level `PauseAllGrids`/feature-disable command fences new
  grid creation and can fence active grids per target, appending normal cancels; it never deletes
  user strategy state or funds. The control plane invokes it through the same ledger API.

### 5.6 Live add and take funds

```text
Client → BFF POST /api/v1/grids/{id}/add-funds | /take-funds
   BFF validates auth/ownership + syntax; reads GetGridFunds for display only
   BFF translates to TransferStrategyFund { direction, asset, amount,
       client_transfer_id, expected_revision? }
         │
         ▼ product ledger leader appends one entry (serialized with fills and fences)
   validate state gate, asset/precision/min/max, cumulative caps, client_transfer_id
   if Add:  debit parent free / credit strategy free
            (risk-reducing: no fresh mark needed; allowed in delivery CloseOnly)
   if Take: compute required_reserve from authoritative holds/ladder/margin + fresh mark
            assert amount <= max(0, free - required_reserve) and post-transfer health
            debit strategy free / credit parent free
   append transfer history + grid transfer event; update seq; no child/ladder/revision change
         │
         ▼ error → typed error (grid_state_conflict / grid_insufficient_funds /
                    grid_insufficient_free_balance / grid_mark_unavailable / grid_lifecycle_blocked)
```

The transfer commits in the same entry as its balance updates—never a saga—and its deterministic
`client_transfer_id` makes retries idempotent. `expected_revision` is an optional CAS guard for a
stale UI; success does not bump `revision` because the grid's risk parameters, fence and ladder are
unchanged. Taking funds that would otherwise breach the replenishment envelope or margin health is
rejected before any balance moves, so normal oscillation never needs an automatic top-up. If an
exceptional later fill (for example fee rounding or a price gap) still cannot fund its opposite
child, the standard `pending_action` + fence path applies rather than a dropped fill or retry loop.
An add that clears `risk_replenish_blocked` removes the halt reason but leaves a `paused` grid paused
until the user explicitly calls `resume`.

## 6. Invariants, concurrency and failure recovery

### 6.1 Non-negotiable invariants

| ID | Invariant |
|---|---|
| I1 | **Single authority.** Every strategy's balances, holds, position, children, status and PnL are authoritative in one product ledger cell. BFF/observer/stream are projections. |
| I2 | **Atomic fill+advance.** A committed fill has, in the same apply entry, either created its deterministic opposite child with hold/intent/outbox or committed a durable fenced/pending record explaining why not. No replay creates a duplicate child. |
| I3 | **Fence dominance.** Once a `revision`/state is fenced, no effect from that revision or earlier may create a new child. Late fills update accounting/inventory only; a close may still reduce the remaining position. |
| I4 | **Reservation before order.** No child submit outbox record exists without its product hold/margin reservation committed in the same ledger entry. Live transfers cannot debit holds or the required reserve; no child can be dispatched after the grid's budget is withdrawn/released. |
| I5 | **Isolation.** A strategy account's assets/position are disjoint from its parent and sibling strategies; transfers are explicit idempotent commands; product liquidation/close affects only the referenced account. |
| I6 | **Determinism.** Ledger/engine `apply` never reads a clock, network, RNG or external mutable state. Plans/effects depend only on committed command inputs, replicated product rules and recorded observations; IDs/keys are deterministic. |
| I7 | **Ordinary orders.** Grid children are normal engine orders; engine matching/snapshot/replay semantics do not depend on grid state; parent user identity is preserved for STP. |
| I8 | **Bounded state.** All reads/pages, candidate scans, grids per user, children per grid, active strategies per cell and terminal retention are bounded; no operation scans a whole cell per tick. |
| I9 | **Conservation.** Parent→strategy→parent and fill/fee/funding/settlement postings conserve product assets and remain zero-sum with existing ledger accounts; user aggregate views sum parent + strategy without double counting. |
| I10 | **Product gates dominate.** A grid cannot enable an order the product would reject: spot no-short/fee/market-hours, perp/delivery margin/price-band/mark/close-only, delivery expiry/settlement. |
| I11 | **Cross-cell safety.** Strategy accounts stay in the owner cell; D21 cross-cell postings remain idempotent; moving a user range includes strategy state and never splits a strategy across cells. |
| I12 | **Live transfer safety.** Add/take are single-entry, idempotent parent↔strategy transfers. Take can only debit `free − required_reserve` and must pass product health/lifecycle gates; add never changes the ladder, children or `revision`, and never auto-resumes a fenced grid. |

### 6.2 Race and failure matrix

| Event / crash point | Required behaviour |
|---|---|
| BFF crashes after sending create/fence command | Ledger outcome is authoritative; retry same idempotency key returns it; stale BFF state is reloaded |
| Observer crashes or is partitioned | Active grid remains fill-driven; triggers/TP/SL wait for a healthy observer (alerted by metrics). No funds/orders are lost or duplicated |
| Observer duplicate/reordered observations | Deterministic decision id + monotonic epoch/revision; first accepted mutation wins, duplicates are no-ops, stale ones rejected |
| Ledger leader crashes during create/fence/fill apply | Raft either commits the whole entry or none; new leader replays committed prefix identically. Strategy/account/child effects are never partially applied |
| Dispatcher crashes after claiming before engine write | Outbox lease expires; retry checks current grid revision/fence; fenced submit is dropped/cancelled, live submit uses same submission key |
| Dispatcher writes engine but crashes before bind | Existing engine `submission`/intent lookup resolves/binds the child; if unrecoverable, existing quarantine path applies, grid marks child unknown and pauses/fences |
| Fill arrives before bind | Existing ingestor retry grace resolves bind; grid settlement hook runs once after binding. Target close-only on unrecoverable failure fences grid children too |
| Cancel/stop races with a fill | Fill settles accounting; fence prevents opposite child; close/stop proceeds against authoritative remaining position. Late fill never resurrects the grid |
| Partial fill then cancel remainder | Filled slice replenishes once; unfilled remainder produces no child; cancel event is idempotent |
| Stop/close command retried or duplicated | `client_command_id` + revision make it idempotent; state remains `stopping` until the same drain/close condition is reached |
| Live add/take races a fill or dispatcher submit | Raft serializes them in one entry each. Fill-first updates holds/reserve before the take; take-first preserves the full remaining envelope. Outbox children with committed holds cannot be withdrawn; an exceptional shortfall uses the existing `pending_action` + fence path |
| Live add/take retried after BFF/leader crash | `client_transfer_id` returns the original committed outcome; no double debit/credit. Optional `expected_revision` guards a stale UI without bumping strategy `revision` |
| Take exceeds reserve, or mark stale / lifecycle gate active | Rejected in ledger apply with `grid_insufficient_free_balance`, `grid_mark_unavailable` or `grid_lifecycle_blocked`; nothing moves and active children are unaffected. Add remains available when risk-reducing |
| Close order rejected by mark/price band/liquidity | Position remains; `stopping` records blocked reason. Recovery/observer may submit a new idempotent close attempt after gate clears; no duplicate close beyond position |
| Manual order cancel/amend on child | BFF returns `grid_managed_order`; external engine/operator cancel is detected as `child_missing`, grid fences and pauses for reconciliation |
| Liquidation/funding/ADL on strategy | Product ledger applies as normal, fences grid and cancels children; terminal/residual state recorded; parent/sibling accounts unaffected |
| Delivery expiry during fill/close | Product lifecycle gates reject new risk; existing expiry cancels/expires children and settles the strategy position; grid ends `expired` after children terminal |
| Spot market close/market-hours transition | Replicated session gate blocks new child activation/replenishment; working cancellations/closes proceed; pending replenish is visible, not silently dropped |
| Strategy/child replay after snapshot restore | Deterministic keys and state replay yield identical strategy/account/child results; no duplicate outbox or double posting |
| Cross-cell counterparty fill | Owner cell settles its strategy posting once; counterparty cell settles its own; no cross-cell lock/coordination added |
| Read replica/stream lags | BFF responses include `seq`; private stream gaps trigger `RESYNC` + fresh snapshot; writes always go to leader and use expected revision |

### 6.3 Invariant tests

Property/model tests for `grid-core` (level precision, inventory bounds, no short spot, neutral
flip constraints, deterministic keys, effect ordering, fence dominance, idempotent observation/fill
replay) plus ledger state-machine tests for:
- create/activate/fund transfer atomicity and rollback on any validation failure;
- live add/take funds across state gates, `required_reserve`/takeable math, product health and
  lifecycle gates, idempotent `client_transfer_id`, and races with fills and outbox submits;
- fill settlement + child hold/intent/outbox in one entry, partial fills, rejects/pending actions;
- pause/stop/close fence vs late fill, unbound submit, cancel race, repeated commands;
- restart/snapshot replay and leader failover with active strategies;
- parent/strategy asset conservation and liquidation isolation;
- cross-cell D21 posting with a strategy order;
- expiry/liquidation/funding hooks fencing the grid;
- deterministic observer decision and stale/conflicting observation rejection.

## 7. Product adapters

`grid-core` sees a normalized rule set and emits product-independent effects. Each ledger adapter
supplies the product facts and turns effects into its own commands/holds. Keeping adapters inside
the product crates preserves separate release trains and lets each ledger reuse its existing
validation/index code.

| Concern | Spot adapter (`ledger`, `Product::Spot`; optional `Product::ForEx`) | Perp adapter (`perp_ledger`) | Delivery adapter (`delivery_ledger`) |
|---|---|---|---|
| Account state | Strategy balances/holds for base + quote; existing fee policy | Strategy USDT collateral/holds; isolated margin/position per `(account, instrument)` | Strategy base-coin collateral/holds; inverse margin/position per `(account, contract)` |
| Mode bounds | `long` only; base never negative; no borrowing | `long`/`short`/`neutral`; long position ≥ 0, short ≤ 0, neutral may cross zero | Same mode bounds on signed contract position |
| Cost/budget | Base inventory for initial sell rungs + quote for initial buy rungs + worst-case fee reserve; fill proceeds/acquired base fund opposite children | Worst-case isolated initial margin over max long/short + worst-case fee reserve; worst-case tier; leverage capped by instrument | Base-coin inverse initial margin over max long/short + base fee reserve; multiplier and tier math reuse |
| Child order | GTC post-only limit, exact deliverable qty after fee/lot policy; no reduce-only flag needed | GTC post-only limit; normal order (non-reduce-only) for ladder; close uses reduce-only | Same as perp with contract-count qty and zero engine fee rate (ledger computes base fee) |
| Risk gates | Spot market-hours/session gate, replicated close-only, min notional/precision | Fresh healthy mark, price band, margin/max position/max order, close-only; funding/liquidation hooks | Same mark/risk gates + contract `CloseOnly`/`ExpiryHalt`/`Settling`; expiry worker owns settlement |
| Observation source | Last trade + trade/sequence identity | Healthy mark view + `mark_epoch`/evidence | Healthy mark view + `mark_epoch`/evidence |
| Accounting | Existing `SettleBatch`; fees from symbol policy; parent/strategy asset conservation | Existing perp fill/margin/fee/funding/liquidation accounting keyed by strategy account | Existing inverse fill/margin/fee/PnL/settlement accounting keyed by strategy account |
| Live add/take reserve | Holds for working children + unheld remaining base/quote envelope + remaining fee buffer | Current position margin + worst-case adverse fill of remaining ladder + fee reserve + `min_health_buffer` at healthy mark; post-transfer health check | Same inverse margin math in base coin; `CloseOnly`/`ExpiryHalt` blocks take with residual position, add allowed until `Settling` |
| Views | Strategy asset balances/fees/PnL; aggregated wallet view | Strategy collateral/position/margin/equity/liquidation/funding/PnL; aggregated account view | Strategy collateral/position/margin/equity/settlement/PnL; aggregated account view |

### 7.1 Spot fee-policy handling

The MVP demo/test targets are existing spot symbols: GBP/USD (`gbpusd`, symbol id 1, tick
`0.00001`, lot `0.01`) and SPYI/USD (`spyiusd`, symbol id 25, tick `0.01`, lot `1`). Each grid
takes base/quote asset ids, price tick, lot step and engine symbol id from the target's replicated
symbol config, and its ledger target from the target's configured ledger target. Buy-rung quote
funding uses `price × quantity` per level, so the funded envelope covers actual notionals; live
transfers use `transfer_step` (`0.01`) currency precision. `Product::ForEx` remains a supported
adapter in `grid-core`/ledger but is not the demo fixture.

The spot symbol's fee asset policy is replicated and not changed for grids. A buy can deliver less
base than its gross filled quantity when the fee is deducted in base. The adapter therefore:

- reserves a fee buffer inside the strategy account when computing the funding envelope;
- sizes sell children from the largest lot-aligned base quantity that the strategy can actually
  deliver after settlement/fees, while preserving the level's cycle attribution; the grid record
  shows the ordered quantity and any fee-reduced quantity explicitly; and
- rejects/creates a durable pending action if rounding/lot constraints would leave a fill unable to
  fund its opposite child, rather than underflowing or dropping the slice.

This is why the pure `grid-core` effect is “open child for filled slice”; the spot adapter chooses
the exact allowed quantity using product fee/precision rules. The functional specification's
quantity invariant and accepted criteria apply to the net deliverable quantity for base-fee
symbols.

### 7.2 Perp/delivery mode bounds and reduce-only closes

- Ladder children are ordinary non-reduce-only limit orders. Under strategy isolation, the
  invariant “total working sells ≤ long position” (long mode) and “total working buys ≤ short
  magnitude” (short mode) holds across fills and replenishment; the adapter asserts the mode bound
  before creating a child and fences the strategy if an external/liquidation event violates it.
- Neutral mode permits crossing zero through normal fills, but every fill still follows the
  existing fill-time margin/risk recheck; the prefunded envelope covers both worst-case long and
  short positions.
- User/take-profit/stop-loss/expiry **close** orders are reduce-only for derivatives and never use
  the ladder flag. The close path never flips and recomputes quantity from the authoritative
  position. The ledger still owns the real margin/risk math; `grid-core` only carries the mode
  constraint and effect shape.
- Liquidation/ADL commands from the existing risk workers operate on any strategy account exactly
  as on a user account. The grid hook fences/cancels children when such a command touches a grid
  strategy, without changing risk-worker logic.

### 7.3 Delivery expiry

Delivery expiry does not need to understand vaults, ladders or grid math. The expiry worker pages
all positions, including strategy accounts, cancels/expires working orders, settles the residual
position and records settlement. The delivery grid adapter maps its strategy lifecycle to
`CloseOnly`/`ExpiryHalt`/settlement events and ends `expired`; it rejects creation/activation when
the contract has insufficient remaining life under policy. Strategy accounts share the existing
base-coin settlement/insurance waterfall rules and are never privileged over user accounts.

## 8. API, BFF and event projection

The public API is defined in the functional spec. Architecturally:

- **Stateless BFF module:** `order_system` adds a grid module that translates public REST/WS to
  product-ledger grid commands/reads. It owns no grid state. User identity/ownership checks use the
  gateway identity (never trusting a user-id header in production). Preview uses product-ledger
  symbol/instrument rules/fees (authoritative), not duplicated constants. Create/lifecycle calls
  carry client idempotency keys and expected revisions; the ledger validates again.
- **No new database:** list/detail/orders/fills/PnL/levels are built from paged ledger reads and
  aggregates. Terminal history retention applies; a future PostgreSQL projection may serve older
  history but is never an order-path authority and cannot change strategy state.
- **Private stream:** the spot BFF projects the authoritative ledger grid list over the existing
  desk socket. One shared watcher per `(target,user)` diffs bounded list reads, is woken by
  matching match-event pages and keeps a bounded frame ring. The client opts in with `grid=1` and
  receives the connect `GRID_SNAPSHOT`, then `GRID_UPDATE`/`GRID_ALERT`; reconnect uses the grid
  cursor with backfill and a lowercase `resync` followed by a fresh snapshot on a gap. Grid frames
  never include full balance/order histories per tick; the client fetches scoped detail on demand.
- **Rate limits/order counts:** public grid writes are subject to the same identity rate limiter.
  Ledger-created child orders are bounded by per-strategy/user caps and reported in order-count
  telemetry so a strategy cannot create an unlimited side door around order limits; policy for how
  child orders count toward `X-MBX-ORDER-COUNT-*` is fixed before launch (recommended: child
  dispatches count toward the user's order budget at the ledger policy layer, with explicit
  preflight rejection on create/replenish rather than surprise mid-grid throttling).
- **Error mapping:** ledger typed errors map to the functional spec's helper `kind`s. Ambiguous
  timeouts remain `504`/retryable with idempotency keys. No raw ledger/internal addresses or
  stack traces cross the BFF boundary; existing sanitized backends policy is preserved.
- **Terminal:** uses one public `/md/ws` and the existing private desk socket; grid snapshot plus
  patched updates; scoped REST only for writes/errors/reconciliation, matching the current
  terminal architecture.

## 9. Deployment, control plane and rollout

### 9.1 What is deployed

No new consensus group or CRD is required for V1:

- **Product ledger binaries** (spot/perp/delivery) include the grid state machine, strategy
  accounts/keys, commands, snapshot version bump and grid reads.
- **Existing dispatchers/ingestors** are upgraded in the same product release train to enforce
  grid fences on dispatch and invoke the atomic grid fill hook during settlement.
- **`grid-observer`** is a small stateless binary/worker per product target or cell. It reads
  public market data + paged ledger candidate lists and submits idempotent observation commands.
  For perp/delivery it can run as a child of the existing per-cell worker supervisor; for spot it
  can be deployed through the existing worker renderer alongside dispatcher/ingestor. It exposes
  `/health`, `/ready` and `/metrics`.
- **Order-system BFF** adds the grid routes/stream module and config/limits/feature flag. It can
  scale independently like the existing BFF.
- **Control plane** extends existing `LedgerService`/`PerpLedgerService`/`DeliveryLedgerService`
  worker/settings sections with grid enablement, per-user/cell limits, observer config and
  readiness/rollout reporting; `OrderSystem` gets grid feature/limits/session-gate projection
  settings. The operator renders observer processes/config and propagates the spot market-hours
  gate to the replicated target state needed by ledger apply. Existing per-product rollout
  gates/quorum checks remain.

### 9.2 Rollout order and compatibility

Grid changes every product ledger schema and the coupled dispatcher/ingestor behavior. The
existing release-train rules apply strictly: **no mixed-version rolling upgrade; upgrade all voters
and coupled workers together or stop the group.**

**Per-product rollout sequence**

1. Deploy grid-aware binaries/config with `grid.enabled=false` to all voters and workers; verify
   snapshot/load/healthy group. In this phase no grid commands are accepted and no grid state is
   created.
2. Switch `grid.enabled=true` (capability advertised by all voters); deploy/scale `grid-observer`;
   enable BFF routes/feature flag.
3. Run smoke/public API tests and rollout gates; enable for a canary user cohort if required.
4. Roll out products in order: **spot → perpetual → delivery**, each behind its own capability
   flag/config so a problem in one crate does not block existing trading in another.

**Snapshot/wire gates**

- Each product bumps its own wire/snapshot schema for strategy accounts/grid state; follow that
  crate's documented old-snapshot policy. A snapshot containing grid state is not readable by a
  pre-grid binary.
- Rolling back to a pre-grid image while grid state exists is **not supported**. Disable new grid
  creation/observer, stop/close/prune active grids as policy requires, or restore a pre-grid
  snapshot with the existing backup/restore procedure; otherwise keep the grid-aware binary and
  use the feature flag/kill switch instead of binary rollback.
- Existing trading, order APIs and engine semantics stay compatible; grid routes are additive and
  hidden when disabled. A pre-grid BFF can still serve existing routes but must not be paired with
  grid state it cannot return; upgrade BFF with the product rollout.

### 9.3 Feature flags and emergency controls

- `grid.enabled` per product/cell: rejects new create/activate and disables dispatch of new child
  intents; existing cancels/closes remain available.
- `grid.create.enabled` per product/symbol/user cohort: creation only.
- `grid.observer.entries.enabled`: start-trigger, range-action and trailing-range evaluation.
  Disabling it leaves fill-driven replenishment and SL/TP evaluation working; armed grids simply
  do not activate while disabled.
- **Risk exits are not load-shed by the entries flag.** TP/SL evaluation and close scheduling stay
  enabled while any strategy can hold a position; only an explicit operator emergency action may
  fence them, with alerts and audit. Under overload, entry/trailing work is dropped first.
- `grid.max_*` runtime limits (grids/user, grids/symbol, children/grid, notional, leverage cap
  policy, cell capacity guard, config-bucket concentration, symbol grid-traffic budget) are
  replicated ledger policy, validated at apply; changing them is an operator command with audit,
  not a BFF-only config.
- Product kill switch (`PauseAllGrids` per target) fences new children and cancels working grid
  children without deleting state/funds; it is distinct from stopping the underlying market. It
  must preserve authorized risk-reducing close paths.

## 10. Capacity, performance and observability

### 10.1 Capacity model

The existing per-product capacity budgets ([ledger scale design](../LEDGER_SCALE_DESIGN.md),
[perp capacity budget](../perp/PERPETUAL_CAPACITY_BUDGET.md), and delivery sizing) remain the
envelope. Grid adds three terms:

1. **Strategy account/position rows.** Spot adds another `(AccountRef, asset)` row set when funded;
   perp/delivery add a collateral account row and a `(AccountRef, instrument/contract)` position
   row plus risk/index entries for each funded/position-holding strategy. A strategy with no
   position/funds holds only its compact grid record.
2. **Grid records and indexes.** One `GridStrategy` plus level/progress aggregates and user/target/
   status index entries per created strategy. Terminal grids are bounded by retention; active grids
   are bounded by per-user/cell policy.
3. **Child intents/outbox/holds.** Up to one child per level at initial activation plus bounded
   partial-fill slices; each child uses the existing order intent/hold/outbox footprint (planning
   values in `LEDGER_SCALE_DESIGN.md`: roughly 0.7–1.0 KiB live per open intent, plus hold/outbox
   overhead). Child intents share the existing terminal retention and dedupe rules; terminal grid
   history retention is bounded separately.

The practical capacity unit is therefore **active grids × (grid count + strategy position
footprint)**, not merely user count. Before enabling grid on a cell:

- define the position/account budget explicitly (strategy positions consume the same 1M-position
  class of budget as users; do not let grid silently push a cell past its 80% split threshold);
- cap active grids per user, children per grid/user and strategy positions per cell, with operator
  alerts near the cap;
- publish a benchmark fixture with representative active grids/orders (for example 10k active
  grids across symbols with mixed ladder sizes) for live heap, snapshot size, snapshot/restore
  time, read pages and apply latency;
- measure per-cell observer candidate volume separately from ledger capacity; candidate reads must
  stay paged even if a cell has many triggered grids.

### 10.2 Latency and throughput budgets

These are acceptance targets to measure, not current performance promises:

| Path | Budget |
|---|---|
| Fill apply overhead for a grid child | Same Raft entry as existing settlement; no extra consensus round for replenishment. Measure incremental p99 against the product's existing fill path and keep within the published ledger apply budget |
| Child dispatch | Reuse existing dispatcher/outbox/batch path; grid metadata must not disable existing target batching or coalescing |
| Trigger/TP/SL decision | Off-ledger predicate evaluation on market observations; at most one small ledger command per accepted transition; no ledger write on a non-crossing tick |
| Fence (pause/stop/close) | One ledger entry sets fence and appends cancels/close; cancel completion bounded by existing dispatcher/engine latency plus retry/backoff for blocked closes |
| Grid reads | Paged, indexed by owner/status/target; list/detail/orders/fills respect existing read budgets and response bounds; no full-cell scans |
| Snapshot/restore | Bounded by retention and caps; benchmark must stay within each product's published snapshot/restore envelope |

### 10.3 Metrics and alerts

Use low-cardinality labels (`product`, `target`, `state`, `reason`)—never `user_id` or `strategy_id`
in metrics labels. Proposed metric groups:

- `grid_strategies{product,state}`, `grid_strategy_accounts`, `grid_children{state}`,
  `grid_pending_actions`, `grid_backlog_oldest_age`.
- `grid_apply_fill_duration`, `grid_fill_to_child_intent_duration`,
  `grid_fence_to_children_terminal_duration`, `grid_close_duration`, `grid_observer_decisions`.
- `grid_activations_per_observation`, `grid_trigger_bucket_active`,
  `grid_traffic_class_queued{class}`, `grid_traffic_class_admitted{class}`,
  `grid_pending_replenish_rejected`, `grid_bulk_close_backlog`, `grid_ws_updates_coalesced`.
- `grid_stale_mark_blocks`, `grid_lifecycle_blocks`, `grid_rejected_replenish`,
  `grid_manual_child_mutations_blocked`, `grid_child_missing`, `grid_quarantine`.
- existing ledger/dispatcher/ingestor lag, retry, close-only, quarantine, snapshot and read-budget
  metrics with grid dimensions where useful.

Alerts: any strategy in `stopping` beyond an operator threshold, pending action backlog growth,
observer unhealthy while armed/active risk rules exist, activation/close bursts exceeding the
configured bucket budget, grid traffic consuming reserved manual/risk capacity, child-missing/
quarantine, cell strategy position/grid capacity above warning threshold, and reconciliation
failures.

### 10.4 Traffic amplification and correlated strategies

Grids add traffic in bursts, not only steady linear load. Users can copy the same parameters
externally (and a future copy-trading product could do so natively), so many strategies can share
the same trigger, grid levels, TP and SL. The design assumes this is normal market behaviour and
defends against it with admission control, shaping and batching rather than trusting configs to
differ.

**What is already bounded per grid**

- A normal fill does not submit an extra consensus command: settlement and at most one opposite
  child intent/hold/outbox commit in the same ingest apply entry. The observer/timer is not on the
  fill path.
- A strategy has at most its configured ladder plus bounded partial-fill slices. A fill creates
  at most one opposite child per filled slice; unfilled cancels create none. An order-count or
  slice-cap breach becomes a durable `pending_action` and fences the grid instead of queueing
  unbounded children.
- Observer work runs on transitions, deduplicates deterministic decisions and never writes on a
  non-crossing tick; candidate reads are paged/indexed, and normal control state is not rewritten.
- Dispatchers already batch/coalesce per engine target into one engine `Batch` (existing
  `--batch-max`/target-concurrency controls) and engine `/write_batch` processes bounded batches in
  one consensus entry. The design keeps those paths enabled rather than adding a per-grid writer.

**Correlated-wave controls**

1. **Admission caps, before the wave exists.** Replicated policy caps `active + armed` grids per
   user, symbol, product cell and strategy-configuration fingerprint (hash/bucket of product,
   symbol, mode, band, count, spacing, quantity, leverage and trigger/TP/SL). Because `armed`
   counts against the bucket, back-to-back start triggers cannot activate an unbounded crowd at
   once. Separate caps apply to trigger-price and TP/SL-price bands. New create/activate over a cap
   returns `grid_crowding_limit` without creating orders; existing grids remain controllable. If
   native copy trading is added later, every copied strategy is an independent strategy under the
   same caps—never a shared trigger/order/position broadcast and never exempt from quotas.
2. **Symbol traffic budget and backpressure.** A replicated per-symbol/per-target grid-traffic
   token budget limits new grid child submissions, activation volume and grid-originated band
   closes. It does not throttle cancels, liquidation/ADL, TP/SL reduce-only exits or manual risk
   actions. When a replenishment cannot be admitted, its fill still settles and the strategy
   records a durable `pending_action` and drains to `paused` (existing rejection rule); it is
   never dropped or replaced by an unbounded retry loop. Admission caps should make this rare;
   pending actions make overload visible and recoverable.
3. **Traffic classes in the dispatcher.** Outbox records gain a traffic class handled by the
   existing per-target dispatcher queues:
   - **risk/control** — liquidations/ADL, TP/SL closes, expiry settlement, operator fences and
     cancels: highest priority with reserved capacity;
   - **manual** — user order entry/cancel/amend: reserved share so grid waves cannot crowd it out;
   - **grid ladder** — normal child submits/replenishments: bounded by the symbol grid budget,
     fair-queued per user/strategy so one strategy or cohort cannot starve another.

   Priority classes are enforced at the ledger dispatcher, the sole engine writer, using reserved
   batch slots/permits; the engine still sees ordinary orders. If measurements later show engine
   admission itself causes priority inversion, a small internal priority field can be added to the
   ledger/engine write contract, but it is not needed for the first design. Risk/manual work is
   never reordered behind a grid batch.
4. **Bulk TP/SL and closes.** Simultaneous SL/TP triggers remain per-strategy fences, but their
   decisions are deduplicated and processed in bounded risk batches; close intents are grouped into
   reduced-size engine batches per target and fair-queued. Retries are bounded per mark/observation
   epoch with backoff, so a thin book or stale mark cannot produce a retry storm every tick. A
   strategy's close never crosses zero and never shares an order/position with another user;
   batching reduces infrastructure overhead without netting or merging user orders. Pacing may
   delay execution and is disclosed as part of “triggers are not guaranteed prices.”
5. **Entry work yields first.** Under pressure, stop admitting new grid create/activation and stop
   start-trigger, range-action and trailing-range evaluation before touching TP/SL evaluation.
   Existing grids can cancel/close; authorized manual and risk traffic retain reserved capacity.
   The emergency sequence is: reject/throttle new grid traffic → continue cancel/risk paths →
   operator fence/pause target grids → disable new grid creation product-wide. Never use load
   shedding to drop fills, holds, pending locks or an already-triggered close.
6. **Noise control in observers and streams.** Each product target shares one market observation
   pipeline and paged candidate index; observers never create a subscription/tick per grid.
   BFF/private-stream updates are coalesced per strategy/revision within a push interval (a busy
   batch of fills sends one latest state, not one frame per fill), with bounded per-socket queues,
   cursor backfill and `RESYNC` snapshots. Grid reads are page/budget limited; no cell-wide scans
   on ticks or UI polling per grid.

**Metrics and enforcement**

Enforcement lives in replicated ledger policy and dispatcher admission, not only in the BFF, so a
client bypassing or copying configs cannot avoid it. Metrics track activation/close burst sizes,
per-bucket active counts, queue depth/age by traffic class, replenishments paused by admission and
reserved-capacity usage. Thresholds are operator configurable and audited; defaults should be
chosen from the per-product capacity benchmark (§10.1–10.2) with explicit headroom for manual and
risk traffic. A copied configuration that trips a cap is a normal admission rejection, not a
system error: the API returns `429`/`409 grid_crowding_limit` (or `grid_limit`) with retry guidance
and suggests reusing the existing strategy rather than creating duplicates.

## 11. Security and compliance

- **Identity and ownership:** production uses the gateway's authenticated user/account and API
  permissions; all grid reads/writes resolve ownership in the product ledger as well as the BFF.
  Strategy accounts are inaccessible across users; IDs are not capability tokens.
- **Managed-order protection:** normal cancel/amend/mass-cancel paths enforce `grid_managed_order`
  so a user script cannot accidentally dismantle or mutate a grid's children; any external/operator
  cancellation is reconciled and fenced, not ignored.
- **Live transfer protection:** parent↔strategy transfers stay internal to the owner's product cell
  and use existing gateway/identity, withdrawal/permission and compliance gates; they create no new
  deposit/withdrawal rail and cannot move another user's funds or bypass external withdrawal policy.
  Take is bounded by `required_reserve` so a strategy cannot remain live while its obligations are
  stripped into the parent account.
- **STP and market abuse:** the engine's STP owner remains the parent user, so a user's manual
  orders and strategy children are treated as the same beneficial owner where STP applies. Grid
  limits, rate/order budgets and audit trails reduce wash-trading/self-trading and runaway-order
  risk. No hidden sub-account is allowed to bypass product permissions or trading bans.
- **Leverage and suitability:** per-symbol/product leverage caps, jurisdiction/account eligibility,
  risk disclosures, and operator kill switches follow the existing product policy. Delivery expiry
  and perp funding/liquidation risks are shown in the terminal and API metadata.
- **Auditability:** all transitions/decisions are replicated and readable by the user; admin/operator
  actions are audited. Logs redact credentials and avoid unnecessary personal data.
- **No custody expansion:** strategy accounts are internal accounting partitions of the existing
  product ledger; they do not introduce new deposit/withdrawal channels or alter external bridge
  backing. Existing compliance documents and real-name/trading-permission gates remain in force.

## 12. Open decisions to resolve before implementation

These are the points where reasonable architects may disagree; they should be decided explicitly
in review and recorded as ADR/decision updates rather than discovered during coding.

| # | Question | Recommendation / trade-off |
|---|---|---|
| D1 | Should neutral perp/delivery grids be allowed to cross zero on the current one-way net model in V1? | Recommended **yes** for feature parity, with prefunded max long/short and the existing fill-time margin recheck. If risk review rejects cross-zero fills, launch `long`/`short` first and add neutral after hedge/position-mode work; do not fake neutral by hiding a flip. |
| D2 | How should spot base-fee symbols size replenished sells and reserve fees? | Recommended: adapter reserves a fee buffer and sizes the opposite sell from the exact net deliverable base after settlement, with explicit attribution; reject/block if rounding cannot fund a lot. Alternative: restrict V1 spot grids to quote-fee symbols—smaller launch surface but breaks symbols whose fee policy deducts base. |
| D3 | Are strategy sub-accounts hidden implementation details or visible wallet sub-accounts? | Recommended: visible per-grid accounts in grid detail and a Wallet section, but parent remains the only external transfer/bridge endpoint. Hidden accounts make reconciliation harder for users; fully independent sub-accounts add transfer/UX scope. |
| D4 | Should a start-triggered grid lock funds at creation or at activation? | **Recommended and assumed by the functional spec:** arm without moving funds; activation atomically computes the plan from the accepted observation and funds/creates children, failing cleanly if funds changed. Alternative: pre-fund a worst-case envelope at creation—avoids activation funding failure but over-reserves and complicates a moving reference. |
| D5 | Grid count/level semantics and cap | Recommended: `grid_count` = number of interior order levels and `N+1` intervals; default policy cap 200, hard ceiling 1,000, operator-configurable. Confirm UI wording so customers do not think lower/upper bounds are also orders. |
| D6 | How do grid-created child orders count against per-user rate/order budgets? | Recommended: count at the ledger policy layer with preflight/create/replenish checks and expose the remaining budget; do not let background fill replenishment surprise-throttle a user or evade limits. Finalizes the existing BFF rate-limit policy for system children. |
| D7 | How is spot market-hours/session state made available to ledger apply? | Recommended: replicate target calendar/session epoch or a trusted session-gate decision into the spot ledger and use the same gate in BFF and grid apply; BFF-only calendar gating is insufficient because the dispatcher bypasses the BFF. Alternative: pause all spot grids via an external worker at session boundaries—more moving parts and clock-trust sensitive. |
| D8 | Should delivery V1 include neutral mode and how early must a grid stop before expiry? | Recommended: support all three modes when margin/risk math is approved; require a minimum remaining-life policy (for example no new grid inside the configured cutoff, existing grids stopped at `CloseOnly`). If delivery liquidity/risk is a concern, launch long/short first. |
| D9 | Where do observation/grid workers deploy? | Recommended: no new CRD; add a `grid-observer` child/Deployment through existing ledger worker rendering/supervisors, with grid enablement/limits added to existing product service specs. Revisit only if observer fan-out needs independent autoscaling. |
| D10 | How long are terminal grid details retained in the ledger? | Recommended: bounded by count/age per cell with a future async history projector; define exact numbers from the capacity benchmark. Keeping unbounded grid history in Raft will grow snapshots; pruning too aggressively loses customer audit trails. |
| D11 | Do we allow live add/take funds and structural edit in V1? | **Recommended and assumed by the functional spec:** live user-directed add-funds and take-funds in V1 for `active`/`paused` grids (and residual take in terminal states), with deterministic `required_reserve` and product health/lifecycle gates. Structural parameter edit remains Phase 3, only from `paused` with expected revision and full revalidation; never mutate a live grid invisibly. |
| D12 | Can one strategy account hold multiple grids or positions? | Recommended: one grid per strategy account for V1; simplifies ownership, PnL attribution, close and capacity. Revisit a reusable strategy account only if customers ask for portfolio-level strategies. |
| D13 | What default concentration caps and grid-traffic budget should apply to copied/identical strategies? | Recommended: replicate `active + armed` caps per configuration fingerprint and trigger/TP/SL bucket, plus a per-symbol grid-traffic token budget with reserved risk/manual capacity. Starting defaults come from the capacity benchmark; operators can tighten per symbol/cohort. Alternative: only per-user limits—simpler, but a copied strategy across many users can still synchronize a burst. |

## 13. Validation and delivery plan

### 13.1 Test layers

1. **`grid-core` unit/property/fuzz tests:** exact arithmetic/rounding, level deduplication,
   mode/inventory bounds, partial-fill slicing, deterministic IDs, fence dominance, idempotent
   observation/fill replay, effect ordering; property tests for conservation/never-overflow and
   reference-model replay of long/random fill sequences.
2. **Per-ledger state-machine tests:** strategy account funding/withdrawals, live add/take funds
   and reserve/health gates, snapshot/replay with grid state, fill+advance in one entry,
   hold/margin reservations, spot fee policy, perp margin/funding/liquidation isolation, delivery
   inverse/expiry/settlement, product gates.
3. **Engine/dispatcher/ingestor integration:** submit/bind/cancel/amend races, partial fills,
   fill-before-bind grace, outbox batch dispatch and fenced submit suppression, observer decision
   idempotency, cross-cell D21 fills, multiple active grids and manual orders on same symbol;
   traffic-class priority/capacity isolation, config-bucket admission limits, bulk TP/SL close
   batching and retry backoff.
4. **Failure/recovery drills:** kill/restart BFF, observer, dispatcher, ingestor, ledger leader and
   follower; network partitions/timeouts; snapshot restore; stale/unhealthy marks; market-hours
   boundary; delivery cutoff/expiry; liquidation/ADL during a grid; external child cancel.
5. **Public API functional suite:** add grid cases to `tests/api` using only public REST/WS
   (create/preview/activate/fill/partial/fence/close/add-funds/take-funds/funds/transfers/
   report/errors/idempotency) with unique users and fixture gaps explicitly pinned rather than
   silently skipped.
6. **Capacity/performance evidence:** benchmark a representative active-grid fixture per product
   (heap, snapshot, restore, apply overhead, observer tick/candidate load, read p50/p99) and record
   results in `docs/PERFORMANCE.md` before enabling a product beyond canary.

### 13.2 Delivery phases

Match the functional spec's phases and use them as rollout gates:

1. **Phase 0 — Decisions and contracts:** resolve §12, freeze `grid-core` semantics, exact
   command/read schemas, strategy-account visibility and limits; add replay/property fixtures.
2. **Phase 1 — Spot vertical slice:** strategy accounts, `grid-core`, spot ledger commands/state,
   fill hook/dispatcher fence, live add/take funds, observer, BFF/terminal grid flow, feature
   flags/kill switch, tests. No perp/delivery changes required for this slice beyond shared library
   API stability.
3. **Phase 2 — Perpetual and delivery:** adapters, strategy positions/margin/risk/liquidation,
   live add/take funds with mark/health and delivery lifecycle gates, delivery expiry, account
   aggregation/terminal product views, product defaults/limits, failure drills.
4. **Phase 3 — Customer polish and scale:** safe edit revisions, trailing range, advanced
   preview/warnings, capacity evidence, scale-out/cohort controls.

### 13.3 Decision record to add on approval

When reviewed, record the approved options/decisions as an ADR (or append to this document's
decision log; M0 decisions are drafted in [GRID_TRADING_DECISIONS.md](./GRID_TRADING_DECISIONS.md)):
chosen architecture C, strategy-account visibility/keying, neutral-mode approval,
spot fee policy, trigger funding model, live transfer reserve/health policy,
limits/retention defaults, and the product rollout order.
The main risks to keep visible are the three-ledger schema/release coordination, strategy-position
capacity consumption, observer/market-data dependency for triggers, and customer misunderstanding
of leveraged grid liquidation/expiry risk; the mitigations are bounded caps/retention, staged
product flags, replicated fences/tests, and explicit UI/API warnings.


