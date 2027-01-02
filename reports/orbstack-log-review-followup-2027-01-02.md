# OrbStack log-review follow-up, backups, repair and spot terminal History — 2027-01-02

Follow-up record for the five OrbStack log-review items, the PostgreSQL projection batching pass,
scheduled backups, audited history repair and the spot terminal My-trades fix. The original
untracked 8-hour log-review report referenced by the earlier `docs/HISTORY.md` entry is no longer
present under `reports/`; this report records the completed outcomes and live evidence.

## Summary

| Area | Status | Live evidence |
|---|---|---|
| Delivery mark log volume | Routine checkpoint/publish lines moved to DEBUG; lifecycle/failure/recovery stay INFO/WARN | `matchengine-delivery-ledger:0.5.0-logreview5`; worker logs no longer emit per-tick mark INFO lines |
| Perp rejection visibility | Dispatcher status listener + reason counters; expected crossing rejects at INFO, unexpected at WARN | `:7202`/`:7212` metrics: `amended_total=5884`, `rejected_total=4`, `unexpected=2`, `post_only_would_cross=2` |
| Liquidity bot request volume / amend 400s | Bounded BFF long-polls, settled responses, intent backoff, dead/quarantined completion, lightweight status reconciliation | BFF admitted rate ~95–107/s → ~55–59/s; 60 s terminal errors only 4 delivery batch 400s; options amend 400s ~29/min → 0 |
| Audited history repair | `POST /history/repair` exact-gap, non-empty, confirm/complete, Lease/fence, durable audit | Live missing-input repair: HTTP 409, gaps stay open, `bar_imports.repair-input-rejected` with SHA-256; 13 tests pass |
| Scheduled backups | Daily signed backup + hourly freshness for all 11 targets | Manager health `backup ok 11/11 fresh` (configured 11 / expected 11 / fresh 11) |
| PostgreSQL projection | Bounded batch lanes + indexed reads | 903→216 checkpoint commits/min, 8,578→2,742 selected updates/min, 101-order spot `allOrders` 55 ms |
| Spot terminal History | Zero-timestamp backfill/fallback, readable 10-column layout, request-based Refresh (no auto-polling); spot simulator/MM flow restores continuous user-1 fills | Four projectors on `0.5.0-historytime1`; zero timestamp rows 0; terminal `0.5.0-historymanual1`; `myTrades` returns 100 latest rows ~1–2 s old; zero background History requests over 8 s of fills |

## Log-review follow-ups

- **delivery-mark:** `log_checkpoint_written` and `log_mark_published` log at DEBUG; startup,
  shutdown, recovery and unhealthy/failure transitions remain INFO/WARN. Tests capture DEBUG and
  INFO output to prove steady-state lines are DEBUG-only. Rolled in
  `matchengine-delivery-ledger:0.5.0-logreview5`.
- **perp-dispatcher:** Optional `--status-addr` serves `/health`, `/ready` and Prometheus
  `/metrics` with `perp_dispatcher_*` counters including `rejected_total`,
  `rejected_unexpected_total`, `rejected_amend_would_cross_total` and
  `rejected_post_only_would_cross_total`. Expected `AmendWouldCross`/`PostOnlyWouldCross` log at
  INFO; every other engine rejection stays WARN. Rolled in
  `matchengine-perp-ledger:0.5.0-logreview5`; live metrics observed on `:7202`/`:7212`.
- **liquidity-rs:** uncommitted sibling-repo fixes use BFF bounded `wait_ms` long-polls for
  place/amend, direct settled-response handling, 50→250 ms intent-poll backoff, dead/quarantined
  completion, lightweight `openOrders` caching for reconciliation and options private terminal
  order drops. 150 tests, clippy and fmt pass; bots rebuilt/restarted. Admitted rate and
  unknown-order amend 400s dropped as listed above.
- **Rollout:** `0.5.0-logreview5` rolled for the operator, perp ledgers, delivery ledgers and
  history service. The operator carries the lease-renewal retry and 45 s default; the manager pod
  remains `0.5.0-perfarch1`.

## Scheduled backups and audited history repair

- **Backups:** daily create/verify/drill/sign/publish and hourly freshness CronJobs
  (`match-backup-quickstart`, `match-backup-quickstart-status`) cover all 11 quickstart targets.
  `match-backup-status` in `match-quickstart` carries 11 fresh records and manager health reports
  `configured=11`, `expected=11`, `fresh=11`, `missing=[]`, `stale=[]`, message
  `all 11 backup target(s) are fresh`.
- **Repair:** `POST /history/repair` requires `confirm=true`, `complete=true`, an exact full-gap
  range, supplied input containing trades inside the gaps, current Lease and durable writer fence.
  It seals derived `1s`/`1m`/`5m` rows, records `bar_revisions` for changed rows and writes
  `bar_imports` audit rows for success or rejection (`repair-input-rejected` / `repair-rejected` /
  `repair-fence-*`). A live missing-input attempt returned HTTP 409, left the gaps open and wrote a
  `repair-input-rejected` audit row with SHA-256. The 2026-12-22 input-loss gaps remain open
  because spool day `20809` was pruned: four symbols stay `input_incomplete` and history `/ready`
  stays 503. No synthetic data closes the gaps.

## PostgreSQL projection optimization

- Bounded L0 accumulator + per-table collapsed L1 lanes in `ledger/src/projector_batch.rs` and
  `perp_ledger/src/projector_batch.rs` with `--commit-max-entries 1024`,
  `--commit-max-bytes 4194304`, `--commit-max-age-ms 1000`.
- Indexed read fixes in `order_system/src/history_projection.rs`: target-scoped filled-notional
  join, `spot_fills_user_order_idx` / `perp_fills_user_order_idx`, numeric `(time_ms, trade_id)`
  income cursor.
- Rolled `0.5.0-pgbatch1`; measurements and rollout details are in
  `reports/postgres-projection-optimization-2027-01-02.md` and `docs/HISTORY.md`.

## Spot terminal My-trades fix

**Root causes:**

1. Grid child orders are created inside deterministic ledger `apply` without a wall clock, leaving
   `engine_order.timestamp = 0`; projected fills/orders therefore stored `time_ms = 0` /
   `engine_timestamp = 0` and rendered as `—`, while the paging/order logic treated them as
   epoch-zero. The history panel also used the six-column orders-table fixed widths for its
   ten-column tables (columns 7–10 had zero width).
2. User 1 had only six genuine spot fills because the spot flow bypassed the resting maker:
   `liquidity-rs`'s spot trade simulator posted and took both legs on simulator account 5, and the
   active user-1000 grid #19 quoted 1.29918/1.30005 inside the user-1 market maker's wider
   `MM_HALF_SPREAD=0.001` ladder. The backend endpoint, ordering, timestamps and projection were
   correct; no new user-1 fills existed to return. A later tight-spread loop without a static fair
   anchor let the maker follow its own book mid upward to ~1.37; `MM_STATIC_FAIR_PRICE=1.29962`
   now anchors the lab spot maker (see the Grid #4 follow-up below).
3. An intermediate terminal build (`0.5.0-historytime2`) added coalesced auto-reloads of the active
   History tab after fills. The user rejected that background backend load; it was removed.

**Changes:**

- `ledger/migrations/0004_backfill_zero_timestamps.sql` and
  `perp_ledger/migrations/perp_0003_backfill_zero_timestamps.sql` backfill existing zero order/fill
  timestamps from `ledger_journal`/`perp_ledger_journal` `committed_at` (fallback `now()`).
- Both projectors use projection time as fallback for new zero timestamps and preserve the first
  nonzero timestamp on conflict upsert; unit tests cover zero fallback, nonzero preservation and
  timestamp overflow.
- Terminal History tables use auto layout, `width: max-content; min-width: 100%` and a horizontal
  scroll wrapper; the orders table's six fixed tracks no longer apply. History stays request-based:
  no `lastOrderReport` effect, timer or live fill/order reload in `OrdersPanel`/`DeskHistoryPanel`;
  data loads on open/tab/scope change, a trimmed-event resync, or explicit **Refresh**.
- Sibling `liquidity-rs` (uncommitted): spot `trade_sim` alternates marketable IOC orders at the
  live best quote (capped to best-level volume) instead of self-contained account-5 maker/taker
  round trips; `scripts/supervise-bots.sh` configures the lab spot maker with
  `MM_STATIC_FAIR_PRICE=1.29962` and `MM_HALF_SPREAD=0.0001`, placing its quotes inside the
  competing grid spread while anchoring fair value. Simulator tests cover BBO
  crossing/capping/crossed-book rejection.

**Verification:**

- Migrations applied at `2027-01-02 03:41:13Z` (spot) and `03:41:18Z` (perp); projectors reconnected
  on `0.5.0-historytime1` with zero restarts.
- PostgreSQL zero-timestamp rows: `spot_fills=0`, `spot_order_history=0`, `perp_fills=0`,
  `perp_order_history=0`; spot user 1 rows now have valid timestamps.
- Spot maker/flow restart at `04:03Z`: user 1 began receiving maker fills every ~1.2–1.5 s from the
  simulator taking the live BBO; `/api/v3/myTrades?symbol=gbpusd&userId=1&limit=100` returned 100
  newest-first rows with the latest time ~1.6–2.1 s old, and no new `OrderModifyRejected` warnings
  appeared after the spot maker restart.
- Browser DOM at `?view=spot&user_id=1` on `0.5.0-historymanual1` (new bundle
  `index-Beg7RVyw.js`): all 10 history headers have positive widths (Time 144, Symbol 61, Side 39,
  Role 45, Price 60, Qty 40, Quote 47, Fee 47, Realized PnL 96, Order 60 px); table width 640 inside
  a 472 px scroll wrapper (`scrollWidth 640`).
- Request-based behavior: with My trades open and fills arriving every ~1.5 s, an 8 s observation
  issued zero `/api/v3/myTrades` requests and the top row stayed unchanged; clicking **Refresh**
  issued exactly one request and updated the top row from `5079038` (12:06:20) to `5079412`
  (12:06:42).
- Terminal rolled via manager to `matchengine-trading-terminal:0.5.0-historymanual1` (1/1 Ready).
  Manager health: `ready=true`, `errors=0`, `warnings=18`; backup `ok 11/11 fresh`.

## Grid #4 pending-action follow-up

- **Cause:** tightening the spot maker without a fixed anchor let its local book-mid feedback drive
  GBP/USD from ~1.2996 to ~1.37. The rapid rise crossed Grid #4's level-4 sell (fill 1 GBP at
  1.30048). The ledger then tried to replenish level 3 buy at 1.29962, but level 3 still carried a
  dormant mark from an earlier post-only sell rejection, so `grid_apply_child_fill` fenced the grid
  with `risk_replenish_blocked` and a durable pending action (the UI showed both the pending alert
  and detail alert). Grid #19 also paused with `order_limit_backlog` during the same move.
- **Fix:**
  - `ledger/src/state/grid.rs`: a replenishment targeting a dormant rung now clears the stale mark
    and lets the engine accept or re-reject the post-only child instead of fencing the grid;
    resume re-evaluates all configured levels; add-funds clears pending `risk_replenish_blocked`;
    drained `stop` clears pending actions.
  - Added unit tests for dormant-level replenishment, resume after stale dormancy, and
    add-funds/stop pending cleanup; full ledger fmt/clippy/tests pass (43 grid tests, 193 total).
  - Sibling `liquidity-rs`: lab spot maker anchored with `MM_STATIC_FAIR_PRICE=1.29962`
    (`scripts/supervise-bots.sh`); restarted bots, old orphaned maker quotes swept, and BBO/fills
    returned to ~1.2995–1.3001.
  - Rolled `matchengine-ledger:0.5.0-griddormant1` to `quick-spot-ledger` and
    `quick-spot-ledger-1` through the manager API; both cells and dispatchers Ready.
- **Recovery and UI check:** added 20 USD to Grid #4 via the public funds API (cleared the stale
  pending action), then resumed it; status is `active`, revision 4, `working_children=8`,
  `pending_action=null`, `dormant_levels=[]`, all 8 levels working. Browser DOM at
  `?view=grid&user_id=1` shows Grid #4 Active with zero `.grid-alert` entries and no
  `.grid-detail-alert`.

## Checks

- `ledger`: `cargo fmt -- --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test
  --locked`, `rustup run 1.95.0 cargo check --all-targets --locked` pass.
- `perp_ledger`: `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test --locked` and the 100k SLO bench (`PERP_SLO_CHECK=1
  PERP_SLO_DECISION_P99_US=100 PERP_SLO_DRAIN_MS=10000 cargo bench --locked --bench positions --
  --check`) pass (`decision_p99=62.79us`, `drain=698.47ms`, `pass=true`); the earlier timing flake
  passed in the full rerun.
- `market_data_system`: `cargo fmt -- --check`, `cargo clippy --all-targets -- -D warnings` and
  `cargo test --locked` pass (45 integration tests, including the previously flaky discovery test).
- `trading_terminal`: `npm run check`, `npm test`, `npm run build` pass after removing the
  auto-refresh code; deployed bundle verified in the browser.
- `liquidity-rs` (sibling, uncommitted): `cargo fmt -- --check`, clippy and full tests pass (150
  tests) after the spot simulator change.
- Rust 1.95.0 MSRV checks pass for `shared` (workspace all-targets), `match_engine`,
  `k8s_control_plane`, `delivery_ledger` and `grid-core`.
- Earlier checks in this pass: `ledger` fmt/clippy/tests, `delivery_ledger` fmt/clippy/tests,
  `order_system` fmt/clippy/tests, `k8s_control_plane` fmt/clippy/tests plus the four kustomize
  targets, and `scripts/check-docs.py`, `scripts/check-pins.py`, `git diff --check` pass.

## Open items

- 2026-12-22 history gaps remain open until authoritative trade input is supplied; `/ready` stays
  503 (see #17).
- Projector journal rebuild/backfill (#38b), lag metrics (#38c), reconciliation (#38d), projection
  DB backup/restore (#38e) and failover (#39c) remain open.
- Full one-command incompatible-upgrade drill (#20a) remains open; scheduled backups are live.
