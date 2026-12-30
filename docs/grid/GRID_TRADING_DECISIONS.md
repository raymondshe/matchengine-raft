# Grid Trading — Decision Record (M0)

| Field | Value |
|---|---|
| Status | **Proposed decisions for sign-off** |
| Date | 2026-12-30 |
| Companion | [Functional spec](./GRID_TRADING_FUNCTIONAL_SPEC.md) · [Architecture](./GRID_TRADING_ARCHITECTURE.md) · [Implementation plan](./GRID_TRADING_IMPLEMENTATION_PLAN.md) |

This record freezes the decisions needed before implementation starts (plan M0.1). Decisions are
numbered as in architecture §12; “accepted for M0” means the implementation proceeds on that basis
unless a reviewer overrides it before code freeze.

| # | Decision | Accepted for M0 | Rationale / consequence |
|---|---|---|---|
| D1 | Neutral perp/delivery cross-zero in V1 | **Yes** | Feature parity with top exchanges; prefund worst-case long and short and rely on existing fill-time margin recheck. Do not fake neutral by hiding a flip. Revisit if risk review rejects cross-zero. |
| D2 | Spot base-fee symbol sizing | **Fee buffer + exact net deliverable base** | Adapter reserves fee buffer and sizes replenished sell from net deliverable lot; reject/`pending_action` on rounding shortfall. Avoids restricting launch symbols. |
| D3 | Strategy-account visibility | **Visible wallet sub-accounts** | Parent remains the only external deposit/withdrawal/bridge endpoint; per-grid accounts appear in grid detail and Wallet for reconciliation. |
| D4 | Trigger-created (`armed`) funding | **Arm without funds; fund on activation** | Activation reference is the first accepted observation, so the envelope cannot be known at creation. Activation transfers, plans and creates children in one entry; failure commits `failed` with no transfer. |
| D5 | Grid-count semantics and cap | **`N` interior levels, `N+1` intervals; default cap 200, hard ceiling 1,000** | Bounds snapshot/order footprint; UI must state bounds are not order prices. Operator configurable. |
| D6 | Child order budget accounting | **Count at ledger policy layer** | Preflight/create/replenish checks and expose remaining budget; dispatcher bypasses BFF, so BFF-only counters are insufficient. |
| D7 | Spot market-hours gate in `apply` | **Replicate target calendar/session epoch into spot ledger** | Grid replenishment is driven by fills through the dispatcher, which never calls the BFF. No wall clock in `apply`. |
| D8 | Delivery neutral mode and cutoff | **All three modes; no new grid inside cutoff, stop at `CloseOnly`** | Matches delivery lifecycle gates; revisit neutral if liquidity/risk review objects. |
| D9 | Observer deployment | **No new CRD; ledger worker rendering** | Spot/perp: worker deployment under existing ledger workers; delivery: `workers.json` supervisor child. Revisit only if fan-out needs independent autoscaling. |
| D10 | Terminal grid retention | **Bounded count/age per user/cell; future async projector** | Keeps Raft snapshots bounded; a grid with children, holds, position or pending transfers is never pruned. Exact numbers set from capacity benchmarks (M4). |
| D11 | Live add/take funds and structural edit | **Live add/take in V1; structural edit in Phase 3** | User-directed parent↔strategy transfers must work while a grid is running; deterministic `required_reserve` protects children. Structural edit requires a fenced `paused` revision. |
| D12 | Multiple grids per strategy account | **One grid per strategy account** | Simplifies ownership, PnL attribution, close and capacity. |
| D13 | Copied-strategy concentration | **Replicated fingerprint/bucket caps + per-symbol grid traffic budget** | Copied configs are normal and must be bounded before reaching the engine; risk/cancel/manual traffic keeps reserved capacity. |
| D14 | Demo/test product target | **Existing spot trading symbols — GBP/USD (`gbpusd`, symbol id 1) and SPYI/USD (`spyiusd`, symbol id 25)** | Grids run on real spot targets using each target's replicated symbol config (base/quote asset ids, price tick, lot step, engine symbol id, ledger target). `Product::Spot` is the MVP path; `Product::ForEx` remains supported by `grid-core` but is not the demo fixture. |

## Frozen implementation semantics (M0.2)

- **Pure core:** `grid-core` owns exact 18-scale `Fixed` arithmetic, level generation, deterministic
  keys, initial child placement, fill/observation/transfer/fence transitions and `required_reserve`
  composition. It reads no clock, RNG, filesystem, network or ledger state. Product adapters own
  fee policy, lot rounding, margin/tier math and hold/margin booking.
- **Semantics version:** `GRID_SEMANTICS_VERSION = 1` is stored on every `GridStrategy` and included
  in grid IDs/effects so future core changes cannot reinterpret committed state.
- **`AccountRef`:** `{ owner_user_id: UserId, strategy_id: Option<StrategyId> }`, local to one
  product ledger cell. User-range sharding still routes by `owner_user_id`.
- **Level math (`N = grid_count`, interior points `i = 1..N`):**
  - arithmetic `P_i = round_tick(lower + (upper − lower) × i / (N + 1))`;
  - geometric `P_i = round_tick(lower × r^i)` where `r` is the largest tick-aligned fixed-point
    ratio with `lower × r^(N+1) <= upper` (pure integer binary search, no floats);
  - levels must be strictly ascending, tick-aligned, deduplicated and strictly inside
    `(lower, upper)`. Rounding collapse or overflow is rejected.
- **Initial placement at reference `R`:** `P_i < R` → Buy; `P_i > R` → Sell; `P_i == R` → dormant.
  `R` must be strictly inside `(lower, upper)` and not on a level.
- **Replenishment:** a filled Buy slice opens at most one Sell at the adjacent higher level, and a
  filled Sell slice at most one Buy at the adjacent lower level; a fill never creates more than one
  opposite child per slice and never creates a child once fenced.
- **`required_reserve(asset)`** = authoritative holds + unheld remaining ladder envelope + remaining
  fee buffer + (for derivatives) current position margin + worst-case adverse fill of remaining
  ladder + operator `min_health_buffer`. `takeable = max(0, free − required_reserve)`.
- **Transfer safety:** live `Add`/`Take` are single-entry idempotent `client_transfer_id` operations;
  `Take` respects `required_reserve` and product health/lifecycle gates; `Add` never changes ladder,
  children or `revision` and never auto-resumes a `paused` grid.
