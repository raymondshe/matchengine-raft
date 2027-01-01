# Grid Trading Service — Implementation Plan

| Field | Value |
|---|---|
| Status | **Proposed — MVP-first execution plan** |
| Version | Draft 2026-12-30 |
| Functional contract | [Grid Trading Functional Specification](./GRID_TRADING_FUNCTIONAL_SPEC.md) |
| Architecture decision | [Grid Trading Architecture Design](./GRID_TRADING_ARCHITECTURE.md) |
| Delivery model | Vertical slice behind per-product capability flags; increment after increment, no big-bang release |

This plan turns the approved architecture shape into executable work. It optimizes for the smallest
shippable customer value first (**Spot MVP**), then extends the same `grid-core`, strategy-account
and fence machinery to perpetual and delivery futures, then hardens scale and adds customer polish.
Every increment leaves the existing products and public routes working.

## 1. Execution principles

1. **Thin vertical slices, each independently verifiable.** No milestone may leave an
   un-flagged half-feature on the order path. Ship `grid-core` → spot ledger → observer → BFF →
   terminal → lab rollout as one gated Spot MVP.
2. **Additive and local to existing authority.** No new Raft group, no new database, no engine
   schema change, no clock in `apply`. Grid state, strategy accounts, holds, margin and the outbox
   live in the owning product ledger cell; child orders are ordinary engine orders.
3. **Every function has a unit test.** Repository rule: 100% function-point coverage for new
   functions. Pure `grid-core` gets property/reference-model tests; ledger commands get
   state-machine and snapshot-replay tests; customer flows get public REST/WS tests.
4. **Policy and admission live in replicated ledger state,** not only in the BFF, because the
   dispatcher bypasses the BFF and copied strategies can synchronize bursts.
5. **No mixed-version rolling upgrades** for any touched ledger. Upgrade all voters and coupled
   workers (dispatcher, ingestor, observer, BFF) together or stop the group; enable with a flag.
6. **Verify on the OrbStack lab through the operator public API**, using existing rollout gates,
   readiness/quorum checks and backups. If an operator API capability is missing, implement it
   rather than bypassing the operator.
7. **Do not commit unless explicitly asked.** Leave work in the tree and report status.

## 2. Scope ladder

| Milestone | Customer value | Products | Ship condition |
|---|---|---|---|
| **M0 — Contracts & freeze** | Approved, unambiguous contracts and reusable pure core | All (contracts), spot (code) | Decisions D2, D3, D5, D6, D7, D10, D11, D12, D13 recorded; `grid-core` + property harness green |
| **M1 — Spot MVP** | Create, preview, run, pause/stop/close, trigger/TP-SL, add/take funds, monitor a grid on **existing spot targets (GBP/USD, SPYI/USD, XAU/USD)** | Spot ledger using each target's real symbol config | All Spot MVP exit gates (§2.2) pass on CI and OrbStack lab |
| **M2 — Perpetual grids** | Leveraged long/short/neutral grids with isolated margin, liquidation/funding, risk exits | + Perpetual | D1 resolved; perp gates and drills pass |
| **M3 — Delivery grids** | Inverse long/short/neutral grids honoring cutoff/expiry/settlement | + Delivery | D8 resolved; expiry/settlement drills pass |
| **M4 — Scale & hardening** | Production capacity evidence, tuned caps, retention/projection, failure drills | Spot + perp + delivery | `docs/PERFORMANCE.md` updated; production gates signed off |
| **M5 — Customer polish** | Safe revisioned edit, trailing range, advanced preview, opt-in profit sweep, shareable configs | All | Same failure/fence matrix re-run; copy/share traffic stays cap-bounded |

### 2.1 Spot MVP — in scope (M1)

Demos, examples and tests use the **existing spot trading symbols** — GBP/USD (`gbpusd`, tick
`0.00001`, lot `0.01`, engine symbol id 1, ledger target 1), SPYI/USD (`spyiusd`, tick `0.01`,
lot `1`, engine symbol id 25, ledger target 5) and XAU/USD (`xauusd`, tick `0.01`, lot `0.01`,
engine symbol id 26, ledger target 6). Each grid resolves its base/quote asset ids,
price tick, lot step and engine symbol id from the target's replicated symbol config. Perpetual
and delivery support follows in later increments; `Product::ForEx` remains an optional adapter.

- **Parameters:** arithmetic/geometric spacing, `lower_price`, `upper_price`, `grid_count`,
  `quantity_per_grid`, `reference_price` or `start_trigger`, `take_profit_price`,
  `stop_loss_price`, `range_action` (`pause` / `close`).
- **Execution:** atomic activation (parent→strategy transfer + initial children/holds/outbox in
  one Raft entry), deterministic fill-driven opposite-child replenishment (including partial
  fills and exact fee/lot rounding), `pending_action` + fence on any rejection, never a dropped
  fill or retry storm.
- **Lifecycle:** `armed → active → stopping → paused/stopped/completed/failed`; idempotent
  pause/resume/stop/close, TP/SL and range exits via the observer, post-only children, managed
  child protection (`grid_managed_order`), external-child reconciliation.
- **Funds:** visible per-grid strategy account; parent↔strategy live **add-funds** and
  **take-funds** with deterministic `required_reserve`; activation funding for triggered grids;
  residual balance return after terminal states.
- **Controls:** replicated policy caps (grids/user, grids/symbol, grid count, notional, child
  orders, rate/order budget), configuration-fingerprint and trigger/TP-SL bucket concentration
  caps, per-symbol grid traffic budget, traffic-class priority for risk/cancel/manual vs grid
  ladder, replicated spot market-hours/close-only gate, feature flags and kill switches.
- **Surfaces:** `POST /grids/preview`, `POST /grids`, `GET /grids`, `GET /grids/{id}`,
  `PATCH /grids/{id}` (risk fields / armed trigger), pause/resume/stop/close, `orders`, `fills`,
  `pnl`, `levels`, `funds`, `add-funds`, `take-funds`, `transfers`; `GRID_SNAPSHOT`,
  `GRID_UPDATE`, `GRID_ALERT` on the existing private desk socket; terminal Grid spot workspace
  and Wallet strategy-account view.
- **Operations:** `grid-observer` rendered by existing worker supervisors, grid config/limits in
  `LedgerService`/`OrderSystem` settings, operator kill switch, metrics/alerts, lab rollout.

### 2.2 Spot MVP exit gates

Acceptance criteria A1, A4, A5, A6 (spot), A8, A9, A10, A11, A13, A14 (spot) from the functional
spec, plus:

- No regression in existing spot ledger, dispatcher/ingestor, engine, BFF or terminal checks.
- 100% function coverage for new `grid-core` and ledger functions; CI matrix green with `--locked`
  where used, Rust 1.95 checks, `tests/api/API-GRD-*` cases, `npm run check/test/build`,
  bench gates, `python3 scripts/check-docs.py`, `python3 scripts/check-pins.py`, `git diff --check`.
- Spot MVP verified on OrbStack lab via the operator public API with flags off→on and a kill-switch drill.

### 2.3 Explicitly deferred

- Perp/delivery strategies until M2/M3; options grids are out of scope.
- Structural parameter edit of a live grid, trailing up/down, opt-in profit sweep automation and
  native copy trading until M5 (external manual copying is allowed from day 1 but bounded by the
  same replicated concentration and traffic caps).
- Backtesting, “AI” parameters, portfolio/multi-symbol grids, cross-margin, hedged positions,
  Binance/OKX bot API compatibility.

## 3. Work breakdown

### M0 — Contracts and freeze (gate before code)

| Task | Deliverable | Verification |
|---|---|---|
| M0.1 Resolve spot-relevant decisions D2, D3, D5, D6, D7, D10, D11, D12, D13 | [Decision record](./GRID_TRADING_DECISIONS.md) frozen for sign-off | Review sign-off |
| M0.2 Freeze `grid_semantics` version, exact-decimal/fee/lot rules, command & read schemas, `AccountRef` keying, `required_reserve` formula | Schema section + `grid-core` API contract | Deterministic golden vectors |
| M0.3 Add `grid-core` crate to the workspace (edition 2024, Rust 1.95 compatible, pure `Fixed` arithmetic) | crate skeleton + property/reference-model test harness | `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, `cargo test` |
| M0.4 Update public route manifest and docs synchronization plan | `tests/api/manifests/routes.json` additions planned; `check-docs.py` impact checked | `python3 scripts/check-docs.py` |

### M1a — `grid-core` pure strategy machine

Implement and unit-test: parameter/level validation (no duplicate or zero-width levels,
overflow/rounding rejected), arithmetic/geometric ladder generation, `plan`, `on_fill`,
`on_child_terminal`, `on_observation`, `on_transfer`, `required_reserve`, fence dominance,
deterministic child/transfer/decision IDs, effect ordering and idempotent replay. No clock, RNG,
I/O, network or wire types.

**Tests:** 100% function coverage; property tests for conservation/never-underflow and reference
model replay of long/random fill sequences; deterministic ID/effect-order tests; fence vs late
fill and transfer-vs-fill ordering tests.

### M1b — Spot ledger vertical slice

1. **Account dimension:** extend `ledger/src/state.rs::AccountKey` / `AccountOwner` / `Bucket` /
   `Hold` (`state.rs:63-126`) with `AccountRef { owner_user_id, strategy_id }` for balances and
   holds; parent `AccountView` (`ledger/src/types.rs:970`) aggregates parent + strategy accounts;
   `Deposit`/`Withdraw`/`BridgeWithdraw` stay parent-only.
2. **Schema/version:** **append** new variants at the end of `ledger/src/types.rs::LedgerCommand`
   (`:381-585`) to keep postcard indices stable; bump `ledger/src/wire.rs::WIRE_VERSION` (7 → 8,
   `:15`) and `ledger/src/store/state_machine.rs::SNAPSHOT_VERSION` (9 → 10, `:51`; `read_snapshot`
   `:560-651` rejects versions outside the supported range); extend `LedgerState`
   (`state.rs:390-421`) with grid records, indexes, strategy transfer log and policy, plus
   `GridChildRef` on `OrderIntent` (`types.rs:159`). Update `validate`, `canonical`/
   `from_canonical` (`:3690`, `:3833`, `:3931`), `state_hash` (`:3998`), snapshot tests and
   `ledger/README.md` / `AGENTS.md` / badges checked by `scripts/check-docs.py`.
3. **Commands and apply:** add `CreateGrid`, `ActivateGrid`, `UpdateGridRisk`, `FenceGrid`,
   `ResumeGrid`, `ApplyGridObservation`, `TransferStrategyFund` (`Add`/`Take`),
   `ReconcileGridChild`, `PauseAllGrids` and policy commands; dispatch them from
   `LedgerState::apply_inner` (`state.rs:1168-1337`). Wire the fill hook at `settle_fill`
   (`:2121`), `settle_batch` (`:2380`) and `apply_fill_to_order` (`:3173`) so
   fill settlement + at most one opposite child hold/intent/outbox commit in the same entry;
   update `consume_hold` (`:3263`) and `finish_order` (`:3288`). Surface gRPC commands through
   `ledger/src/api.rs::LedgerApiService` and `ledger/src/client.rs`.
4. **Dispatcher/ingestor:** extend `ledger/src/types.rs::OutboxRecord` (`:257`) with a traffic
   class; update `ledger/src/dispatch.rs::Dispatcher::run_once_with_preview` (`:925-989`,
   `claim_outbox` `:937`), `dispatch_records` (`:994-1312`) and `batch_request` (`:180`) for
   reserved risk/manual capacity, fair-queued grid ladder and revision/fence checks before
   dispatch (existing flags in `ledger/src/bin/dispatcher.rs::Opt` `:18-66`). Keep
   `ledger/src/ingest.rs::Ingestor`, `engine_event_from_match` (`:1750-1845`) and
   `SpotRouter::apply_spot_cell_ops` (`:1168-1204`) bind/idempotency behavior; add grid
   settlement hook after bind resolution. Protect children from manual cancel/amend.
5. **Policy and market gate:** replicated grids/child/notional/rate caps (alongside existing
   caps in `state.rs:4089-4098`), config-fingerprint and trigger/TP-SL bucket caps, per-symbol
   grid token budget, deterministic `pending_action` on over-budget replenishment, and a
   replicated spot session/close-only gate consulted in `apply` (not just BFF).
6. **Live transfers and close:** atomic `TransferStrategyFund` with `client_transfer_id` and
   `required_reserve` enforcement; bounded spot close/exit slippage path; terminal retention
   alongside `terminal_orders` / `prune_terminal_orders` (`:3340`).
7. **Reads/CLI:** `GetGrid`, `ListGrids`, `GetGridOrders`, `GetGridFills`, `GetGridPnl`,
   `GetGridFunds`, `GetGridTransfers`, `GetStrategyAccount`, `GridDecisionCandidates`; expose
   admin/create/limit reads in `ledger/src/bin/ledger-cli.rs`.

**Tests:** extend the direct `LedgerState::apply` test pattern in `ledger/src/state.rs:4192-7100`
(helpers `engine_order`, `deposit`, `place_buy`, `settle`, `bind`, `engine_fill`, `state.validate()`,
`canonical`/`from_canonical` round-trips) with grid commands/functions and randomized fill+
transfer sequences; add snapshot encode/decode/version tests in
`ledger/src/store/state_machine.rs:684-1001`; add Raft/failover/snapshot-restart cases in
`ledger/tests/{single_node,cluster,dispatch_e2e,dispatch_batch,ingest_e2e}.rs`.

### M1c — `grid-observer` stateless worker

Rendered through the existing ledger worker supervisor (no new CRD). Shares one market
observation pipeline per target; paged/cursor-based `GridDecisionCandidates`; deterministic
evidence-bearing commands for start-trigger activation, TP/SL and range action; deduplicated
decisions, bounded candidate reads, retry backoff per observation epoch, `entries.enabled` and
risk-exit-not-load-shed rules. Emit observer metrics and alerts.

**Tests:** predicate/epoch/revision validation, duplicate/reordered observation idempotency,
observer crash/partition behavior, entries kill switch while TP/SL remains active.

### M1d — Order-system BFF and private stream

Add a `grid_api.rs` route module and register it in `order_system/src/main.rs` (`HttpServer::new`
`.service(...)` block), wired through `order_system/src/state.rs::DemoApp` and
`order_system/src/ledger_flow.rs::LedgerEnforcement` (same `client_key` idempotency and error
mapping pattern as `ledger_flow.rs`, `perp_flow.rs`, `delivery_flow.rs`). Use gateway-derived
identity, `action_headers_ok` / `X-Demo-Action`, and `rate_limit.rs` identity/rate/order-count
limits (grid writes and ledger-created children must count toward order budgets). Add grid routes
to `docs/API_REFERENCE.md` in the same change: `scripts/check-docs.py::check_routes` scans all
Actix route attributes and fails on undocumented routes.

Private stream: extend `order_system/src/private_stream.rs` connect `SNAPSHOT` and frame loop
with coalesced `GRID_SNAPSHOT`/`GRID_UPDATE`/`GRID_ALERT`, using `event_hub.rs` backfill/cursor,
`private_limits.rs::PrivateSocketLimiter`, and `load_shed.rs` drain semantics. Map errors through
`order_system/src/error.rs::ErrorEnvelope` including `grid_crowding_limit` and
`grid_insufficient_free_balance`.

**Tests:** BFF unit tests for translation/error mapping; add `tests/api/cases/spot/API-GRD-*/`
(directory-discovered by `tests/api/build.rs`), update `tests/api/manifests/routes.json`, and
satisfy `cargo run --quiet --locked --manifest-path tests/api/Cargo.toml -- --check-contract`.

### M1e — Terminal grid workspace

Add `TerminalView` entries in `trading_terminal/src/components/Header.tsx` and
`trading_terminal/src/lib/session.ts`, wire view dispatch in `src/App.tsx`, add
`src/lib/grid.ts` REST calls (using `lib/desk.ts` `fetchJSON`/`postJSON` with `X-Demo-Action`),
and a `src/components/grid/GridPage.tsx` with spot create ticket + live preview, ladder on
chart/table, managed children, inventory/PnL/fees, pause/resume/stop/close, TP/SL/range controls,
and add-funds/take-funds controls showing `free`/`reserved`/`takeable` before confirmation. Extend
`usePrivateFeed.ts`, `lib/deskSnapshot.ts` and `lib/deskPatch.ts` for `GRID_SNAPSHOT`/
`GRID_UPDATE`/`GRID_ALERT` with `RESYNC`, and add strategy sub-accounts to `WalletPage.tsx`.
WebSocket-first: scoped REST only for writes/errors/reconciliation.

**Verification:** `npm run check`, `npm test` (add cases to `trading_terminal/tests/`),
`npm run build`; lab UI walkthrough.

### M1f — Control plane, flags and OrbStack lab rollout

No new CRD (D9): extend `k8s_control_plane/src/model.rs` (`LedgerServiceSpec`, `LedgerWorkers`,
`OrderSystemSpec`), `validate.rs`, and `render.rs` (`render_ledger_service`,
`ledger_worker_deployment`, spot dispatcher/ingestor workers, `order_system_config`,
`render_order_system`) with grid enablement, replicated policy limits, observer config,
session-gate projection and readiness reporting. Render `grid-observer` as a ledger worker
deployment for spot/perp and as a `workers.json` supervisor child for delivery (M3). Keep `crd.rs` counts and `deploy/crds.yaml`
unchanged unless a CRD is explicitly added. Render the four kustomize targets CI checks
(`deploy`, `deploy/quickstart`, `overlays/lab`, `overlays/production`). Upgrade all spot voters
and coupled workers together via the operator public API with `grid.enabled=false`, verify
health/quorum, then flip `grid.enabled=true`; run `scripts/operator-acceptance.sh`, smoke and
kill-switch drills on the lab; document the lab procedure in `docs/RUNBOOK.md` /
`docs/ORBSTACK_LAB.md`.

### M2 — Perpetual grids

Resolve D1 (neutral cross-zero). Append grid variants to `perp_ledger/src/types.rs::PerpCommand`
(`:975-1247`) and bump `perp_ledger/src/wire.rs::WIRE_VERSION` (8 → 9) and
`perp_ledger/src/store/state_machine.rs::SNAPSHOT_VERSION` (9 → 10, `MRPPSNAP`), extending
`CanonicalState` conversions (`perp_ledger/src/state.rs:306/:354/:422`, `:385-556`). Extend
`PerpState` (`state.rs:560-651`) and `AccountKey` (`:99-153`) with `AccountRef` for collateral,
`positions: (AccountRef, InstrumentId)`, `reduce_reserved`, `user_positions`, `instrument_positions`,
`risk_index`, `conditionals`/`conditional_index` and `decisions`. Add `long`/`short`/`neutral`,
strategy margin/fee reserves, `position_risk` (`:4699`), `liquidation_candidates` (`:4761`),
`start_liquidation_inner` (`:5288-5667`), funding sweep hooks (`:4831`, `:4885`, `:4993`) and
fill+replenishment inside `PerpState::apply_inner`. Use the existing decision-validation chain
(`trigger_conditional` `:3005-3198`, `set_mark_checkpoint` `:6088`): deterministic decision id,
`mark_epoch >= self.mark_epoch`, `position_seq`, `reason`/`evidence`, `DecisionRecord`, otherwise
`StaleMark`/`DecisionConflict`. Extend `perp_mark::MarkEngine::trigger_once`
(`perp_ledger/src/mark.rs:414-489`, `--trigger` in `bin/perp-mark.rs`) and traffic-class dispatch
(`perp_ledger/src/dispatch.rs::PerpDispatcher`, `perp_ledger/src/ingest.rs::PerpIngestor`/`PerpRouter`
for D21). Add live add/take with post-transfer health checks, BFF/terminal aggregation, and
`k8s_control_plane` wiring (`PerpLedgerServiceSpec` `model.rs:2180`, `PerpLedgerWorkers` `:2472`,
`render.rs::perp_ledger_risk_objects`/`perp_ledger_worker_objects`/`render_perp_ledger_service`:
`:6718-6963`; fix `PerpLedgerRelease::can_roll_to` default 8/8 `:2343-2361` to match the new
version). Tests in `perp_ledger/src/state/tests.rs`, `tests/{perp_e2e,perp_pipeline,perp_ha,
perp_router}.rs` plus stale-mark, single-strategy liquidation/ADL, live-transfer and copied TP/SL
drills; SLO bench `positions` with `PERP_SLO_CHECK=1`. Roll out perp behind its own flag.

### M3 — Delivery grids

Resolve D8. Append grid variants to `delivery_ledger/src/types.rs::DeliveryCommand`
(`:1115-1406`), bump `delivery_ledger/src/wire.rs::WIRE_VERSION` (1 → 2) and
`delivery_ledger/src/store/state_machine.rs::SNAPSHOT_VERSION` (1 → 2, `MRDLVSNAP`), and extend
`CanonicalState` (`delivery_ledger/src/state.rs:290`). Extend `DeliveryState` (`:324-419`),
`AccountKey` (`:101+`) and `positions: (AccountRef, ContractId)`; reuse checked inverse math in
`delivery_ledger/src/math.rs` (`initial_margin:79`, `maintenance_margin:104`,
`liquidation_price:200`, `settlement_pnl:258`) with existing strategy holds (`required_order_hold`
`:3031`, `place_intent` `:3052`), `position_risk` (`:5172`), `liquidation_candidates` (`:5231`),
`start_liquidation_inner` (`:5616`) and `settle_delivery_batch` (`:2560`). Enforce
`DeliveryContractStatus` gates (`types.rs:150-185`: `accepts_new_risk` = `Trading`,
`accepts_reduction` = `Trading|CloseOnly`, `is_terminal` = `Settled|Delisted`), minimum remaining
life at create/activate, `set_contract_status` (`:2490`), `fresh_mark_price` (`:2469`) and
`set_mark_checkpoint` (`:6336`, `max_mark_deviation_bps`). Add the missing grid-observer to the
existing `workers.json` supervisor family via `k8s_control_plane/src/render.rs::delivery_worker_specs`
(`:7844-8023`) and extend `DeliveryLedgerServiceSpec` (`model.rs:2820`),
`DeliveryLedgerWorkers` (`:3431`), `DeliveryLedgerRelease::can_roll_to` (`:2906`) and
`render_delivery_ledger_service` (`:8170`). Live add is risk-reducing until `Settling`; take is
blocked with residual position under `CloseOnly`/`ExpiryHalt`; working children cancel and grid
ends `expired` after settlement. Tests in `delivery_ledger/src/state/tests.rs` plus inline
`expiry.rs`/`liquidation.rs`/`mark.rs`/`math.rs` suites and `tests/read_seq.rs`; cutoff/expiry/
settlement and live-transfer drills. Roll out delivery behind its own flag.

### M4 — Scale and hardening

Benchmark representative active-grid fixtures per product (heap, snapshot, restore, apply
overhead, observer tick load, read p50/p99), record in `docs/PERFORMANCE.md`; tune default caps
and concentration/traffic budgets from measured headroom for manual and risk orders; bound
terminal history and define async history projection policy; observer scaling if needed; full
restart/failover and cross-cell D21 drills; production rollout gates.

### M5 — Customer polish

Safe revisioned structural edit from `paused` (reusing live transfer rules), trailing up/down
range, advanced preview/warnings, opt-in profit sweep, shareable strategy-config import/export
and any future native copy-trading feature—all as independent strategies under the same
replicated caps, never a shared trigger/order/position broadcast.

## 4. Verification matrix

| Layer | What is verified | Commands / gates (`.github/workflows/ci.yml`) |
|---|---|---|
| Pure core | Every `grid-core` function, properties, conservation, deterministic replay, fuzz seeds | `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo test --workspace --locked` (shared-grid job) |
| Ledger state machine | All new commands/functions, strategy accounts, holds/margin, reserve math, live transfers, fences, snapshot/replay, failover | Touched-crate fmt/clippy/`cargo test --locked`; MSRV job `rustup run 1.95.0 cargo check --all-targets --locked` for `shared`, `match_engine`, `k8s_control_plane`, `delivery_ledger`; engine tests with `MATCHENGINE_TEST_TIMEOUT_SCALE=2` |
| Engine / workers | Dispatcher fence, traffic classes, bind/cancel races, partial fills, observer decisions, D21 cross-cell fills | `match_engine` clippy/test, `async-wal`, `bench-regression` (`apply_path`, `book_replay`, `replay_mix --check`), worker/restart drills |
| Public API | Native grid routes through BFF, idempotency, error kinds, stream snapshot/patch/resync, old-route compatibility | `api-tests` job: `tests/api` fmt/clippy/test/--check-contract; `tests/api/run-all.sh`; `tests/api/API-GRD-*` + `manifests/routes.json` |
| Terminal | Grid UI flows, exact decimals, accessibility, WS-first patching | `trading-terminal` job: `npm ci`, `npm test`, `npm run build` |
| Manifests / docs | Kustomize targets, docs counts/versions/routes, action/Docker pin rules, whitespace | `hygiene` job `check-pins.py`/`check-docs.py`; `manifests` job four `kubectl kustomize` builds; `scripts/operator-acceptance.sh render/run`; `git diff --check` |
| Benches | Apply/snapshot/restore/read budgets | Bench gates per `AGENTS.md` (`--locked`, `PERP_SLO_CHECK=1` where applicable); `docs/PERFORMANCE.md` |
| Lab | Feature-flag off→on, kill switch, restart/failover, copied-strategy burst | Operator public API rollout on OrbStack lab, `scripts/test.sh kill` for leftovers, `docs/RUNBOOK.md` / `docs/ORBSTACK_LAB.md` |

## 5. Sequencing and parallelism

```text
M0 (decisions + grid-core contract)
   └─► M1a (grid-core implementation + property tests)
          ├─► M1b (spot ledger + dispatcher/ingestor + policy) ──┐
          └─► M1c (grid-observer worker) ─────────────────────────┤
                                                                   ├─► M1d (BFF + WS + API tests)
                                                                   │      └─► M1e (terminal)
                                                                   └─► M1f (control plane + lab rollout)
                                                                          └─► M2 (perp) ─► M3 (delivery)
                                                                                 └─► M4 (scale/hardening)
                                                                                        └─► M5 (polish)
```

- M1b and M1c proceed in parallel once `grid-core` API is frozen; M1d can begin against the
  frozen command/read schemas while ledger implementation finishes.
- BFF/terminal work lands behind a flag with grid routes disabled by default; mainline never
  exposes an incomplete strategy to users.
- Per-product flags isolate rollout risk: a perp or delivery delay cannot block Spot MVP.

## 6. Rollout and rollback policy

1. **Upgrade all voters and coupled workers together** for the product being enabled; never mix
   pre-grid and grid-aware voters. Planned version bumps: spot wire **v7→v8** / snapshot **v9→v10**;
   perp wire **v8→v9** / snapshot **v9→v10** (`MRPPSNAP`); delivery wire **v1→v2** / snapshot
   **v1→v2** (`MRDLVSNAP`). All command variants are appended to keep postcard indices stable;
   snapshots containing grid state are unreadable by pre-grid voters. Update the rollout contract
   table in `AGENTS.md`, crate READMEs, `PerpLedgerRelease::can_roll_to` defaults and doc badges
   checked by `scripts/check-docs.py`; verify load/health/quorum before enabling.
2. **Flag sequence:** deploy with `grid.enabled=false` → health/quorum/snapshot check → enable
   `grid-observer` and BFF routes → `grid.enabled=true` → smoke and public API tests → canary
   cohort → general availability.
3. **Emergency controls:** `grid.enabled`, `grid.create.enabled`,
   `grid.observer.entries.enabled`, `PauseAllGrids` and replicated `grid.max_*` policy. TP/SL and
   close scheduling stay enabled while positions exist; only an explicit operator emergency
   action may fence them.
4. **Rollback:** never downgrade to a pre-grid binary while grid state exists. Disable new
   creation/entries, drain or close grids per policy, and keep the grid-aware binary; a binary
   rollback requires restoring a pre-grid snapshot through the existing backup/restore procedure.
5. **Lab verification:** deploy via the operator public API on OrbStack lab; if the operator API
   cannot express a needed step, implement the capability rather than shelling around it.

## 7. Decision freeze points and risks

| Decision | Freeze before | Risk if deferred |
|---|---|---|
| D2 spot base fee sizing, D5 grid-count cap, D6 child order budget, D7 replicated session gate | M0/M1a | Wrong ladder math or BFF-only gating bypassed by dispatcher |
| D3 strategy-account visibility, D10 terminal retention, D11 live transfers, D12 one grid per account, D13 concentration/traffic caps | M0/M1b | Snapshot/schema rework and unbounded copied-strategy bursts |
| D1 neutral cross-zero | M2 | Wrong perp margin/position bounds |
| D8 delivery neutral and min remaining life | M3 | Expiry settlement surprises |
| D4 trigger funding, D9 observer deployment | M1b/M1c | Activation failures or worker fan-out surprises |

| Risk | Mitigation |
|---|---|
| Three-ledger schema/release coupling | Per-product flags and staged rollout; spot MVP does not touch perp/delivery schemas |
| Strategy rows consume cell capacity | Explicit account/position/grid/child caps and benchmarks before GA (M4) |
| Copied strategies trigger synchronized waves | Replicated fingerprint/bucket caps, per-symbol token budget, dispatcher traffic classes, bulk close batching |
| Observer dependency for triggers/TP-SL | Stateless replicas, deterministic decision IDs, stale-epoch rejection, risk exits not load-shed |
| Live take-funds could strand working ladder | Deterministic `required_reserve`, holds/margin protected, product health gates, transfer serialized with fills |
| Customer misunderstanding of leveraged/expiry risk | Preview warnings, explicit disclosures, UI status that never claims flat before authoritative flat |

## 8. Definition of done for the Grid feature

- [ ] Every decision in §7 recorded with rationale; spec and architecture docs aligned.
- [ ] 100% function-point unit test coverage for all new functions; property/state-machine/integration
      tests and public `tests/api/API-GRD-*` cases green.
- [ ] Full CI matrix for touched crates, Rust 1.95 checks, doc/pin/whitespace checks, bench gates.
- [ ] Spot → perpetual → delivery rollout completed on OrbStack lab through the operator public API,
      with flag off→on and kill-switch drills recorded.
- [ ] Capacity/apply-latency/burst/read budgets measured and recorded in `docs/PERFORMANCE.md`.
- [ ] `docs/API_REFERENCE.md`, `docs/PROJECT_STRUCTURE.md`, crate READMEs and `TODO.md` updated to
      reflect the shipped surface.

## 9. Code seam map

Exact anchors for the first-pass implementation (line numbers are from the current working tree and
will drift as code lands; use symbol names as the durable reference).

| Area | Files / symbols | Change |
|---|---|---|
| Pure core | New workspace crate `grid-core/`; add to root `Cargo.toml` | `GridParams`, `PlanInput`, `Effect`, `plan`, `on_fill`, `on_child_terminal`, `on_observation`, `on_transfer`, `required_reserve` |
| Spot ledger schema | `ledger/src/types.rs` (`LedgerCommand`, `OrderIntent`, `OutboxRecord`, `AccountView`), `ledger/src/state.rs` (`AccountKey`, `AccountOwner`, `Hold`, `LedgerState`), `ledger/src/wire.rs::WIRE_VERSION`, `ledger/src/store/state_machine.rs::SNAPSHOT_VERSION` | Append-only command variants, `AccountRef`, `GridStrategy`, indexes, wire/snapshot bumps |
| Spot ledger apply | `ledger/src/state.rs` (`apply`, `apply_inner`, `place_intent`, `settle_fill`, `settle_batch`, `apply_fill_to_order`, `consume_hold`, `finish_order`, `validate`, `canonical`, `state_hash`) | Grid commands, atomic fill+replenishment, live transfers, fences, policy |
| Spot workers | `ledger/src/dispatch.rs::Dispatcher` / `dispatch_records`, `ledger/src/bin/dispatcher.rs`, `ledger/src/ingest.rs::Ingestor` / `SpotRouter`, `ledger/src/bin/ingestor.rs`, `ledger/src/api.rs`, `ledger/src/client.rs` | Traffic classes, reserved capacity, fence checks, fill hook, reads |
| Spot tests | `ledger/src/state.rs:4192+`, `ledger/src/store/state_machine.rs:684+`, `ledger/tests/{single_node,cluster,dispatch_e2e,dispatch_batch,ingest_e2e}.rs`, `ledger/benches/` | State-machine, randomized invariant, snapshot/replay, Raft/failover, bench coverage |
| Perp schema/state | `perp_ledger/src/types.rs` (`PerpCommand`, `Position`), `perp_ledger/src/state.rs` (`AccountKey`, `PerpState`, `position_risk`, `liquidation_candidates`, `start_liquidation_inner`, funding sweeps, `trigger_conditional`), `perp_ledger/src/wire.rs`, `perp_ledger/src/store/state_machine.rs`, `perp_ledger/src/state/tests.rs` | `AccountRef` positions/margin, wire v9/snapshot v10, evidence-bearing decisions |
| Perp workers/control | `perp_ledger/src/mark.rs::MarkEngine::trigger_once`, `perp_ledger/src/bin/perp-mark.rs`, `perp_ledger/src/dispatch.rs`, `perp_ledger/src/ingest.rs::PerpRouter`, `k8s_control_plane/src/{model,render}.rs` (`PerpLedgerServiceSpec`, `PerpLedgerWorkers`, `perp_ledger_risk_objects`, `perp_ledger_worker_objects`), `perp_ledger/tests/`, `perp_ledger/benches/positions.rs` | Grid observer/trigger, traffic classes, D21, rollout, SLO bench |
| Delivery schema/state | `delivery_ledger/src/types.rs` (`DeliveryCommand`, `DeliveryContractStatus`), `delivery_ledger/src/state.rs` (`DeliveryState`, `place_intent`, `set_contract_status`, `settle_delivery_batch`, `fresh_mark_price`, `set_mark_checkpoint`), `delivery_ledger/src/math.rs`, `delivery_ledger/src/wire.rs`, `delivery_ledger/src/store/state_machine.rs`, `delivery_ledger/src/state/tests.rs` | Inverse `AccountRef` positions, lifecycle gates, wire v2/snapshot v2 |
| Delivery workers/control | `delivery_ledger/src/{mark,expiry,liquidation}.rs`, `delivery_ledger/src/bin/delivery-worker-supervisor.rs`, `k8s_control_plane/src/render.rs::delivery_worker_specs` (`workers.json`), `k8s_control_plane/src/model.rs` (`DeliveryLedgerServiceSpec`, `DeliveryLedgerWorkers`), `delivery_ledger/tests/read_seq.rs` | Grid observer as supervisor child, expiry/settlement hooks, rollout |
| BFF routes | `order_system/src/main.rs` (`HttpServer::new`, `.service(...)`), new `order_system/src/grid_api.rs`, `order_system/src/api.rs::action_headers_ok` | Native `/api/v1/grids/*` routes, idempotency, CSRF |
| BFF enforcement | `order_system/src/state.rs::DemoApp` / `EngineBackend`, `order_system/src/ledger_flow.rs::LedgerEnforcement` / `client_key`, `order_system/src/routing.rs::RoutedClient`, `order_system/src/rate_limit.rs`, `order_system/src/error.rs::ErrorEnvelope` | Ledger command translation, budget/order-count charging, typed errors |
| Private stream | `order_system/src/private_stream.rs` (`SNAPSHOT` build, frame loop), `order_system/src/event_hub.rs`, `order_system/src/private_limits.rs::PrivateSocketLimiter`, `order_system/src/load_shed.rs` | Grid snapshot/update/alert frames, cursor backfill, coalescing |
| Terminal | `trading_terminal/src/components/Header.tsx::TerminalView`, `src/lib/session.ts`, `src/App.tsx`, new `src/components/grid/GridPage.tsx`, new `src/lib/grid.ts`, `src/lib/desk.ts`, `src/hooks/usePrivateFeed.ts`, `src/hooks/useDesk.ts`, `src/lib/deskSnapshot.ts`, `src/lib/deskPatch.ts`, `src/components/WalletPage.tsx` | Grid workspace, REST client, WS patching, wallet strategy view; tests in `trading_terminal/tests/` |
| Control plane | `k8s_control_plane/src/model.rs` (`LedgerServiceSpec`, `LedgerWorkers`, `OrderSystemSpec`), `src/validate.rs`, `src/render.rs` (`render_ledger_service`, `ledger_worker_deployment`, `order_system_config`, `render_order_system`), `src/operator.rs` | Flags, limits, observer rendering, readiness; no new CRD (`src/crd.rs` unchanged unless D9 changes) |
| Manifests | `k8s_control_plane/deploy/kustomization.yaml`, `deploy/quickstart/`, `overlays/lab/`, `overlays/production/`, `deploy/crds.yaml` | Render/verify the four CI-checked kustomize targets |
| Docs checks | `scripts/check-docs.py` (`check_routes`, `check_versions`, `check_crds`), `scripts/check-pins.py`, `scripts/generate-rust-docs.py`, `docs/API_REFERENCE.md` | Document all new routes; keep wire/snapshot badges and CRD/route counts aligned |
| Public API tests | `tests/api/build.rs`, `tests/api/src/routes.rs`, `tests/api/manifests/routes.json`, `tests/api/cases/spot/API-GRD-*/` | Auto-registered cases and `--check-contract` parity |

## 10. Implementation progress (priority order)

| Item | Status | Evidence |
|---|---|---|
| M0.1 decisions frozen | **Done** | [Decision record](./GRID_TRADING_DECISIONS.md) including D14 existing spot targets (GBP/USD, SPYI/USD, XAU/USD) |
| M0.2/M0.3/M1a `grid-core` crate | **Done** | `grid-core/`: 29 unit + 4 property tests, clippy/fmt/1.95 checks, `cargo run --example spot_demo` (GBP/USD rules) |
| M1b.1–M1b.3 spot ledger core slice | **Done (flag-gated)** | `ledger/src/grid.rs`, `ledger/src/state/grid.rs`: `AccountOwner::Strategy`, append-only grid commands (wire v9 / snapshot v12), GBP/USD create/arm/activate/fence/resume/observation/live add-take/policy handlers, per-strategy engine symbol id; 104 unit tests + full ledger integration suite passing; `grid.enabled=false` by default |
| M1d BFF grid routes (`/api/v1/grids*`) + ledger `ListGrids` read | **Done (Spot MVP)** | `ledger/proto` + `ListGrids` RPC, `order_system/src/grid.rs`, `grid_api.rs`, `state/grid.rs`; target-aware symbol rules from `gbpusd`/`spyiusd`, create/list/action/add-take/policy routes |
| M1e Terminal Spot Grid workspace | **Done (Spot MVP)** | New `grid` view/tab, `trading_terminal/src/components/grid/GridPage.tsx`, `src/lib/grid.ts`, target tick/lot validation + grid tests, build passes |
| #69g Binance-style terminal redesign | **Done (Spot MVP)** | Two-column chart/ticket layout, live `/md/klines` candlestick chart with draggable/tick-snapped Lower/Upper range handles and Fit, per-strategy detail over new BFF reads (`GET /api/v1/grids/{strategy_id}` + `/levels`, `/orders`, `/fills`, `/pnl`, `/transfers` backed by `ListGridTransfers` and projected fills), transfer history + idempotent `client_transfer_id`, live refresh triggers over the existing private desk stream, shared `components/bots/BotWidgets.tsx` for spot/perp/delivery labels |
| M1b.4 fill hook, traffic-class dispatcher, observer, admission controls (#69b/#69c) | **Done (Spot MVP)** | Wire **v10** / snapshot **v14**: atomic fill settlement on strategy accounts + opposite-child replenishment (partial slices, fee/lot rounding, post-only dormant, managed-child protection, pending_action/fence, max-orders/entries budgets), strategy hold/outbox rollback, traffic-class claim reservation, fingerprint/trigger/TP-SL concentration + per-symbol/order-count caps, `GridDecisionCandidates`/`ApplyGridObservationWithEvidence`, and stateless `grid-observer` binary; unit/integration tests cover fill/replay/rollback/fence/admission/observer kill switch |
| #69d spot grid private stream and post-stream terminal controls | **Done (Spot MVP)** | Opt-in `grid=1` projection on the existing desk socket: `GRID_SNAPSHOT`/`GRID_UPDATE`/`GRID_ALERT`, shared adaptive ledger-list watcher, 512-frame ring, `grid_limit` cursor backfill and `resync` + fresh snapshot on gaps; terminal list/detail use the stream with REST fallback/reconciliation, revisioned TP/SL/range editing via `PATCH /api/v1/grids/{strategy_id}`, drain/close alerts, exact decimal formatting and extended tests |
| M1e/M1f remaining | **Partial** | Control-plane observer/flags rendering and kill-switch drill (#69e) and public `API-GRD-*` cases/docs sync (#69f) remain tracked in `TODO.md` |
