# Engineering history

Completed work record moved out of [`TODO.md`](../TODO.md). Newest first; `git log -- TODO.md` preserves the full inline record from earlier revisions.

- **2027-01-02 — Perp router rejected-page cursor safety and terminal late-fill recovery (rolled).**
  - **Incident:** a resting reduce-only buy on target 1 was filled after a normal
    opposite order had already reduced the user's position. `ApplyPerpEvents`
    rejected the page with `InvalidOrder`, but the router's trailing empty
    `ApplyPerpPostings` cursor sentinel still ran in the same non-placement batch
    and advanced the persisted cell cursor past the rejected page. After the
    operator reopened the target and restarted the router, the rejected
    fills/lifecycle events were silently skipped and stale ledger orders/positions
    remained.
  - **Page-batch guard:** `PerpState::apply` now recognizes a router page batch
    (event/posting commands followed by the empty cursor sentinel). After the
    first rejection, later commands in that page batch — including the sentinel —
    are consumed with rejection responses and projection entries but are not
    executed. Their sequence numbers and response count remain intact. Earlier
    successful commands keep their own cursors at their last event, but the page
    boundary is never committed. A restart after resolving the cause replays from
    the preserved cursor. No wire or snapshot version change.
  - **Late-fill recovery:** the reduce-only flip guard still applies to live
    orders, but a late fill on an already-terminal order now settles
    volume/position without reopening it, including reduce-only orders, matching
    the documented late-fill contract in both `PageProjection` validation and
    the real fill path. Operators can cancel the stale open order(s) through the
    normal route until terminal, clear the gate on every cell, and restart the
    halted router; the rejected page then replays and settles the engine fills.
    If the mismatch is still present the page rejects and re-latches close-only
    instead of being skipped. The match-time engine-side reduce-only race remains
    fail-closed and an engine-position-aware guard remains the follow-up.
  - **Checks:** `perp_ledger` fmt/clippy, Rust 1.95 check, 184 library tests and
    the full `--locked` suite (including router splitting, router HA leader
    failover, projection, scale and status suites) passed. New regressions cover
    a rejected page preserving the cursor, retry succeeding after terminal
    cancel, and later commands/sentinel not executing after an earlier failure.
    Updated the perp README, V1 contract, design note and RUNBOOK recovery
    procedure; `check-docs.py`, `check-pins.py` and `git diff --check` pass.
  - **Rollout:** built and tagged `matchengine-perp-ledger:0.5.0-routerfix1`;
    upgraded `quick-perp-ledger` and `quick-perp-ledger-1` through the manager
    public perp-ledger upgrade API at 05:40:20Z. Both services reached `Ready`
    with 1/1 voters and managed workers Ready on the new image; the router and
    projectors stayed on their existing images because the fix is in the ledger
    state machine. Manager health remains `ready=true`, `errors=0`, warnings 18,
    operator `ok` and 17/17 watches; both cells report target 1
    `close_only=false`. The rejected page from the original incident was already
    past its persisted cursor and cannot be retroactively replayed by this
    deployment; the lab's stale ledger orders are gone and no historical state
    rewrite was performed.

- **2027-01-02 — OrbStack log-review follow-ups, scheduled backups, audited history repair and spot terminal History fix (rolled).**
  - **Log-review follow-ups:** `delivery-mark` routine checkpoint/publish lines are DEBUG with
    lifecycle/failure/recovery at INFO/WARN (`matchengine-delivery-ledger:0.5.0-logreview5`; tests
    capture DEBUG vs INFO output). `perp-dispatcher` exposes optional `--status-addr`
    `/health`/`/ready`/`/metrics` rejection-reason counters and logs expected
    `AmendWouldCross`/`PostOnlyWouldCross` at INFO while unexpected rejections remain WARN
    (`matchengine-perp-ledger:0.5.0-logreview5`; live metrics `amended_total=5884`,
    `rejected_total=4`, `unexpected=2`, `post_only_would_cross=2`). `liquidity-rs` bots use bounded
    BFF long-polls, settled-response handling, intent-poll backoff, dead/quarantined completion
    and lightweight status reconciliation (uncommitted sibling-repo changes, 150 tests; BFF
    admitted rate ~95–107/s → ~55–59/s; options amend 400s ~29/min → 0). Operator, perp/delivery
    ledgers and history service rolled on `0.5.0-logreview5`; manager pod remains
    `0.5.0-perfarch1` (operator carries the lease-renewal retry/45 s default).
  - **Scheduled backups and audited repair:** the OrbStack quickstart lab runs daily signed
    create/verify/drill/publish and hourly freshness CronJobs for all 11 targets
    (`match-backup-quickstart`/`-status`, manager health `backup ok 11/11 fresh`). The history
    service exposes audited fail-closed `POST /history/repair` (exact gap coverage, non-empty
    input, `confirm`/`complete`, current Lease/fence, `bar_imports`/`bar_revisions` audit; 13
    tests, README). Live missing-input repair returned `409`, kept gaps open and recorded
    `repair-input-rejected` with SHA-256; the 2026-12-22 gaps remain open because spool day 20809
    was pruned (four `input_incomplete` symbols, history `/ready` 503).
  - **Terminal History fix:** deterministic grid child orders/fills could record timestamp 0. Both
    projectors now backfill existing rows from journal commit time
    (`ledger/migrations/0004_backfill_zero_timestamps.sql`,
    `perp_ledger/migrations/perp_0003_backfill_zero_timestamps.sql`), fall back to projection time
    for new zero timestamps and preserve the first nonzero timestamp on upsert (fallback/overflow
    unit tests). Four projectors rolled on `0.5.0-historytime1`; live zero-timestamp counts are
    0/0/0/0 and `myTrades` returns valid times. The terminal's ten-column History tables now use
    auto layout inside a horizontal scroll wrapper instead of the orders table's six fixed tracks.
    History stays request-based: the `0.5.0-historytime2` coalesced live-reload prototype was
    removed after user feedback about backend overhead, so the table loads on open/scope change or
    an explicit **Refresh** click only (`matchengine-trading-terminal:0.5.0-historymanual1`). The
    user-1 spot history gap was also a fill-flow issue: `liquidity-rs`'s spot trade simulator now
    sends alternating marketable IOC orders at the live BBO instead of self-contained account-5
    round trips, and the lab spot market maker quotes with `MM_STATIC_FAIR_PRICE=1.29962` and
    `MM_HALF_SPREAD=0.0001` inside the competing user-1000 grid spread, so user 1 receives
    continuous maker fills without self-referential mid drift. Verified live:
    `/api/v3/myTrades?symbol=gbpusd&userId=1&limit=100` returns 100 newest-first rows with times
    ~1–2 s old; an 8 s observation of open History during ongoing fills issued zero background
    `myTrades` requests; clicking Refresh issued one request and updated the top row (`5079038` →
    `5079412`); all ten columns have positive width (table 640 px in a 472 px scroll region).
    Manager health `ready=true`, `errors=0`, `warnings=18`; full report in
    [`reports/orbstack-log-review-followup-2027-01-02.md`](../reports/orbstack-log-review-followup-2027-01-02.md).
  - **Grid pending-action follow-up:** the tight spot-maker/simulator loop drifted GBP/USD from
    ~1.2996 to ~1.37 because the symbol has no external mark and the maker followed its own book
    mid; the move crossed Grid #4's level-4 sell. Its level-3 replenishment was then fenced as
    `risk_replenish_blocked` because the rung still carried a stale post-only dormant mark. The lab
    spot maker now uses `MM_STATIC_FAIR_PRICE=1.29962`; the ledger re-evaluates dormant levels on
    replenishment and resume, clears stale pending replenishment on add-funds/resume/stop, and has
    unit tests for all three paths. Rolled `matchengine-ledger:0.5.0-griddormant1` to both spot
    ledgers; Grid #4 recovered active with 8 children and the grid UI shows no alerts or pending
    action.
  - **Grid fill-side follow-up:** `grid-core::on_fill` rejected legitimate fills of opposite-side
    replenishment slices because it compared the fill side to the level's initial side; this fenced
    Grid #21 (`risk_replenish_blocked`) and left a pending action. `on_fill` now validates only that
    the level exists, allowing replenished slices to fill and replenish again; grid-core and ledger
    tests cover opposite-side fills and added `matchengine-ledger:0.5.0-gridside1`. Grid #21 was
    recovered (funds + `reconcile` + `resume`) to active with 8 working children and no UI alerts.
  - **Checks:** ledger, perp-ledger, order-system, delivery-ledger, market-data and control-plane
    fmt/clippy/tests pass; perp-ledger 100k SLO bench passes
    (`decision_p99=62.79us`, `drain=698.47ms`); Rust 1.95.0 MSRV checks pass for shared, engine,
    control plane, delivery ledger and grid-core; `trading_terminal` check/tests/build; sibling
    `liquidity-rs` fmt/clippy/150 tests; `scripts/check-docs.py`, `scripts/check-pins.py` and
    `git diff --check`.

- **2027-01-02 — PostgreSQL projection read/write optimization: batched projector lanes and indexed history reads (rolled).**
  - **Baseline and review:** a 60-second live window inserted 7,371 journal rows through only 903
    projector checkpoint transactions (8.16 rows/transaction) and 8,578 updates across the selected
    current-state/history/checkpoint tables; the database also measured 34.0 commits/s. The BFF's
    spot `allOrders` filled-notional subquery omitted `target_id` and could not use
    `spot_fills_order_idx`, making a 101-order query time out at 10 s. Per-order fill lookups were
    167.3 ms / 4,407 buffer hits at spot and 1,909.8 ms / ~1,596 reads at perp because no
    user/order-sequence index existed; the income cursor concatenated and `lpad`ed text, preventing
    an index bound. The audit also found low-use current-state indexes, duplicate
    `ledger_orders`/`order_intents` writes, ~7 GB of journal/entry retention, a 2 GiB PVC declaration
    over an 8.8 GB data directory, and leftover integration streams (`reports/postgres-projection-optimization-2027-01-02.md`).
  - **Write path:** added `ledger/src/projector_batch.rs` and `perp_ledger/src/projector_batch.rs`,
    adapting the queue-of-queues pattern to a bounded L0 page accumulator and collapsed per-table L1
    lanes. Projectors commit a batch at `--commit-max-entries 1024`, approximate
    `--commit-max-bytes 4194304` or `--commit-max-age-ms 1000`; repeated keys retain only the final
    row and sequence. Journal, entry and fill rows use multi-row inserts; current-state and history
    upserts use one `jsonb_populate_recordset` statement per lane per 500-row chunk, with explicit
    batched deletes for tombstones. Checkpoint, journal idempotency and payload-hash conflict
    detection remain in the same transaction under the stream advisory lock. Added
    `spot_fills_user_order_idx` and `perp_fills_user_order_idx` migrations and exposed the batch
    flags in both projectors and all four quickstart projector Deployments.
  - **Read path:** the spot filled-notional subquery now includes `f.target_id = o.target_id`; the
    income cursor is parsed into numeric `time_ms`/`trade_id` and applied as an index-friendly bound
    plus numeric tie-break. Fixed the env-gated spot fill fixture to assign distinct order sequences
    as its assertions intended and updated the queue/ledger/perp-ledger docs.
  - **Checks:** PostgreSQL 16 integration tests for both projectors and the BFF history store
    (rollback, replay/payload conflict, snapshot replacement, idempotent replay, exact decimals)
    passed against a local pinned container. Ledger 187, perp-ledger 174 and order-system 256 tests
    (2 env-gated ignored, plus drain) passed with fmt/clippy; the control plane passed 485 library
    tests plus its CLI, backup and 21 quickstart tests, fmt/clippy, Rust 1.95 check and all four
    kustomize renders. Rust 1.95 checks passed for ledger, perp-ledger and order-system;
    `scripts/check-docs.py`, `scripts/check-pins.py` and `git diff --check` pass.
  - **Rollout and live verification:** built and tagged `matchengine-ledger`, `matchengine-perp-ledger`
    and `matchengine-order-system` as `0.5.0-pgbatch1`; patched the four raw projectors directly and
    upgraded the BFF through the manager API. All four projectors and three BFF replicas are Ready on
    the new images with zero restarts; manager health is `ready=true`, `errors=0`, warnings 18,
    operator ok and 17/17 watches. Both indexes exist (spot 38 MB, perp 18 MB); startup migration
    briefly blocked fill writes for ~10 s before all projectors reconnected. In a second 60-second
    window journal volume rose 7,371→7,585 rows while checkpoint commits fell 903→216/min (-76.1%)
    and rows per transaction rose 8.16→35.1; selected table updates fell 8,578→2,742/min (-68.0%).
    Live plans: 101-order spot `allOrders` 55.0 ms; spot per-order fills 0.160 ms/41 buffers; perp
    per-order fills 0.200 ms/182 buffers; the income plan now uses `perp_fills_user_time_idx` with a
    `time_ms <=` index condition. Live BFF calls returned 200 for 101 allOrders rows, 2 spot
    order-filtered fills, 2 perp order-filtered fills, and 50 income rows with a next cursor (the
    second income page had no overlap). Follow-ups: prepared BFF statements, HOT/fillfactor tuning,
    duplicate-table and low-use-index decisions, journal retention, PostgreSQL capacity sizing,
    test-stream cleanup, and a non-blocking `CREATE INDEX CONCURRENTLY` migration path.

- **2027-01-02 — OrbStack 8-hour log review: delivery lifecycle projection and terminal access-log volume (rolled).**
  - **Window and findings:** reviewed 2027-01-01 15:49–23:49 UTC across all pods, events, pod top and
    service health (original untracked 8-hour note; outcomes superseded by
    [`reports/orbstack-log-review-followup-2027-01-02.md`](../reports/orbstack-log-review-followup-2027-01-02.md)). 64/64 pods were Ready with no
    Warning/Error events and no restarts; node CPU was ~8% and memory ~80%. The 339 WARN lines were
    295 expected perp bot amend/post-only rejects, 24 OpenRaft heartbeat timeouts, 15 perp
    mark-source failures and 5 delivery mark warnings; the one TDengine ERROR was a benign
    `sync-timer` line. The terminal handled **20,063 requests in 199.74 s (~100.44 req/s)**, mostly
    local maker polls, and rotated its pod log after 199.74 s (~4.8 MB). The dedicated history
    service remained fail-closed over four 2026-12-22 input-loss gaps (`ready=false`, four
    `input_incomplete` symbols; active 270326 bars unsealed) and was left open for an explicit
    replay/repair path.
  - **Delivery lifecycle fix:** the replicated ledger had settled and delisted both 2026-12-25
    delivery contracts, but the operator's `LiveContract` projected the desired CR spec status
    (`trading`), the BFF preferred that stale target phase, and the terminal ticket only checked
    `phase`. Delivery observations now carry replicated console contract statuses; `LiveContract`
    and per-contract `MarketDataRegistration.contract.phase` use the observed lifecycle (spec only
    as fallback), `render_delivery_ledger_service_with_live` feeds the registration renderer, the BFF
    gives live terminal statuses priority over stale targets and applies effective trading-status
    time gates, and the terminal ticket falls back to a blocked `tradingStatus`. After rollout both
    261225 contracts report `status=delisted`, `phase=delisted`, `tradingStatus=EXPIRED`; both 270326
    contracts remain `trading`.
  - **Terminal access logs:** nginx now maps `$status` and keeps only 4xx/5xx access entries
    (`/healthz` remains off). Nginx config passed `nginx -t`; a live container logged a 404 and 502
    while suppressing 200s. In the lab, the final 90-second check contained only 400/409 entries and
    a 30-second measurement grew by 3,426 bytes (114 B/s), versus roughly 24 KB/s before.
  - **Checks:** `order_system` fmt/clippy and 257 tests (2 ignored); `k8s_control_plane` fmt/clippy,
    **485** lib tests, CLI/backup suites and 21 quickstart tests, including new billboard and delivery
    registration phase tests, plus Rust 1.95 check; `trading_terminal` check/tests/build and the new
    nginx access-log test; `check-docs.py`, `check-pins.py` and `git diff --check`.
  - **Rollout:** built `0.5.0-logreview2` for the BFF and terminal and rolled them through the manager
    upgrade APIs (BFF 3/3 Ready under HPA, terminal 1/1 Ready, zero restarts); built
    `matchengine-k8s-control-plane:0.5.0-logreview2` and then `0.5.0-logreview3` and rolled
    `quickstart-operator` (final pod holds the Lease, zero restarts, no reconcile error). Manager
    health reports `ready=true`, `errors=0`, `warnings=18`, 17/17 CRD watches; all 65 pods Ready.
    The operator logged no errors/warnings after the final roll. Open follow-ups: history replay/repair,
    11 backup targets unconfigured, delivery-mark per-tick INFO logs (96.2% of delivery worker lines),
    and expected perp crossing rejections still at WARN.

- **2027-01-01 — History writer SQL path optimization (rolled `matchengine-marketdata:0.5.0-sqlopt2`).**
  - **Finding:** after `0.5.0-histfix1` restored the history writer, steady-state TDengine traffic was ~48–51 SQL requests/s (two `bar_state` fence SELECTs per upsert, three bar inserts per active symbol/tick, and one checkpoint insert per symbol/tick), consuming ~380–500m TDengine CPU under host liquidity-bot load. The previous lower CPU baseline had coincided with the fenced writer writing nothing for ~18 h, not a healthy steady state.
  - **Owned fence fast path:** startup, dynamic add and Lease recovery/uncertainty use durable fence checks; the Lease manager now exposes an uncertainty generation bumped on renewal failure/timeout, holder loss or renewed ownership. Every symbol is marked for fence recheck before its next write; the flush tick performs one pre-check and one post-check per symbol across all pending intervals, while a healthy verified Lease uses plain `upsert_owned`/owned upserts without per-write fence SELECTs. `upsert_fenced` remains the split-brain/REST-tail path.
  - **Checkpoint throttling and 1s batching:** `bar_state` writes stay immediate at startup/shutdown, minute-boundary crossing, revisions, gaps/recovery and lease/fence changes, and routine progress is throttled by `--history-checkpoint-interval-ms` (default 5000 ms). Pending 1s rows batch up to `--history-flush-delay-ms` (default 2000 ms) into one subtable INSERT while 1m/5m keep their tick/boundary schedule; pending keys retain bounded wait time and flush on shutdown/removal. Routine batch deferral still holds finality and keeps status `lagging` until flush but no longer emits a warning every batch; new helpers cover lease uncertainty, batching, checkpoint cadence and lag classification.
  - **Checks:** `shared` fmt/clippy/tests (28 ledger-kit + 22 service) and Rust 1.95 check; `market_data_system` fmt/clippy, 165 lib tests, full `--locked` suite (history 56, ws 45, discovery 11, plus archive/parity/transport), including new tests for batched 1s flushes, throttled checkpoints, revision-triggered checkpoints, crash/restart recovery between checkpoints, fence refresh after renewal failure and split-brain stale-writer rejection. `scripts/check-docs.py`, `scripts/check-pins.py` and `git diff --check` pass.
  - **Rollout and live verification:** built `matchengine-marketdata:0.5.0-sqlopt1` then `0.5.0-sqlopt2` and rolled `quickstart-marketdata-history` through the manager public API (`image` only; release unchanged). History pod is Ready with zero restarts; the manager symbol monitor reports 23/23 tradableReady and historyReady with 23 live symbols and no quarantine, and there are no new gaps/dropped rows/failures. Steady-state SQL rate dropped from ~50.9/s to ~14.8–20.8/s and TDengine cgroup CPU from ~380m to ~21–33m; node CPU averaged ~775m with the bots still running (vs ~1.1–1.7 cores before). Latest `bars_1s` timestamps for `gbpusd`/`xauusd`/`btcusdt-perp` advanced to the current second; the four pre-existing legacy delivery symbols remain `input_incomplete` and hold `history.ready=false` as before. Only the routine warning on bounded 1s batch pending was fixed in `sqlopt2` and re-rolled.

- **2027-01-01 — Spot Grid close drain, child-placement repairs and historical chart parity.**
  - **Close drain:** `FenceGrid(close)` now drains the strategy's ladder, places one market sell in the separate grid close-order namespace for the lot-rounded sellable base balance, excludes that managed close from child counts/cancellation bookkeeping, retries it through `ReconcileGridChildren` when an older binary left a `stopping`/`close` fence with no live close order, and completes only after the strategy base account is flat (sweeping sub-lot dust back to the parent). Close fills decrement `filled_qty` without replenishing; fills/terminal events still flow through the normal dispatcher/ingestor path. Added ledger tests for close placement, full fill + dust sweep completion, and reconcile retry.
  - **Creation and dormancy repair:** initial spot-grid activation now registers `grid_symbol_ids` before `place_grid_children` so children carry the target's configured engine symbol id instead of the fallback id `1`; wrong-symbol rejections no longer mark levels post-only dormant, and reconcile clears legacy all-dormant/zero-child grids so a normal resume can restore the ladder.
  - **Historical chart:** the Grid workspace now loads `/md/klines` with the selected interval and `limit=500` (matching the spot terminal), offers shared `1s/1m/5m/15m/30m/1H/4H/1D` interval tabs and `MA`/`EMA`/`BOLL`/`VWAP` overlays via shared `ChartControls`, folds the live trade feed through `BarStore` into every interval, updates candles/overlays incrementally, shows seconds on the `1s` axis, and keeps the header's 24h change/high/low on independent 5m stats. Interval and indicator preferences persist with the shared terminal chart keys; tests cover the interval list/labels, live bar snapshots up to 500 bars, and 24h-stat merging.
  - **URL user sync:** `applyViewToSearch` mirrors the active trading user id into the URL `user_id` query and replaces stale values on mount, user switch and view switch, so the address bar and the **Trading user id** input cannot disagree; added `session.test.ts` coverage for replacing stale values, normalization and absent-id preservation.
  - **Live filter default:** the Grid workspace **My Grids** filter now defaults to **Live** on mount and resets to **Live** when the target/user/view context resets; rolled `matchengine-trading-terminal:0.5.0-gridlive1`.
  - **Docs and checks:** updated `README.md`, `README_CN.md`, `trading_terminal/README.md`, `ledger/README.md` and `docs/API_REFERENCE.md`; `trading_terminal` `npm run check`, full `npm test` and `npm run build`; `ledger` fmt/clippy, 183 lib tests and full `--locked` suite; `scripts/check-docs.py`, `scripts/check-pins.py` and `git diff --check` pass.
  - **Rollout and live verification:** rolled `matchengine-ledger:0.5.0-gridclose1` to both spot ledgers and `matchengine-trading-terminal:0.5.0-gridchart1` (followed by `0.5.0-gridchart2` for the `user_id` URL sync) to `quick-terminal` through the manager public API. Reconciled Grids #13, #14 (XAU/USD) and #15 (GBP/USD): all three are `completed` with `fence_target=none`, `working_children=0`, `pending_action=null` and zero base inventory (USD 285.32718998 / 286.02838284 / 79.90743823388 returned to their strategy balances); the live terminal cleared the pending-close alert and shows grid #15 as **Closed · position is flat**. Live browser checks confirm the interval tabs request `/md/klines?interval=1h|30m|1d&limit=500`, indicators toggle and persist, all indicator constants render without console errors, a stale `?user_id=1` link normalizes to `user_id=1000` matching the header input, and switching the input to user 1 then back to 1000 updates the URL both times.

- **2027-01-01 — General wallet consolidation and PostgreSQL history fallback on trimmed private events.**
  - **General wallet:** removed the embedded trade-ticket wallet panel (`AssetsPanel`) entirely so Spot/Perp/Delivery/Options views contain no wallet surface; the Wallet page header is **General wallet**. Reorganized it into four product cards — **Spot wallet** (balances with available/locked), **Perpetual wallet** (wallet balance, available, margin used, unrealized PnL, balances, spot funding shortcut), **Delivery wallet** (inverse base-coin collateral, margin, unrealized PnL via `size * multiplier * (1/entry - 1/mark)`, spot funding shortcut) and **Options wallet** (premium/stress-margin collateral, spot funding shortcut) — plus perp risk/funding, the unified transfer form (product cards jump to it prefilled), filterable transfer history, perp positions, delivery positions and the all-accounts table. Added shared `walletProductTitle`, `positionUnrealizedPnl` and inverse `deliveryPositionUnrealizedPnl` helpers with tests.
  - **Trimmed event fallback:** `usePrivateFeed` no longer shows `"Event history trimmed; waiting for new events."`; a trimmed resync or skipped page increments `historyVersion`, `useDesk` reconciles open orders/perp account via REST, `useWallet` refreshes perp state/assets on trimmed account frames, and `DeskHistoryPanel` reloads the active My trades/My orders tab from the PostgreSQL-backed history endpoints. The debug section is labeled live-tail-only with a note that durable fills/orders come from PostgreSQL history.
  - **Checks:** `trading_terminal` `npm run check`, full test suite (wallet view, snapshot/trim fallback source guards, desk history, grid/options etc.) and `npm run build` pass; `git diff --check` passes.
  - **Rollout:** built and rolled `matchengine-trading-terminal:0.5.0-wallet3` through the manager public API; live browser checks confirm the trade views have no wallet panel and the General wallet tab carries the Spot, Perpetual, Delivery and Options product cards, risk, transfer, positions, history and all-accounts sections. A layout follow-up rolled as `matchengine-trading-terminal:0.5.0-layout1` moved Perp/Delivery positions above the full-width Asset history and All accounts tables, widened the panels and increased table typography/padding (12px text, 9px × 12px cells) with stacked layouts below 1120px; headless checks at 1440/1280/1024/390 px report no page overflow or clipped desktop cells.

- **2027-01-01 — OrbStack 8-hour log review: staggered ledger snapshots, snapshot CPU headroom and log-volume reduction.**
  - **Window and findings:** reviewed the last 8 h of `match-quickstart` logs plus events and metrics. At `:27:25`/`:57:25` UTC the delivery-btc, delivery-eth and both perp-ledger 30-minute snapshot timers fired in lockstep (the options ledger fired at its own `:23:58`/`:53:58` phase). Each 30–54 MiB snapshot took 1.8–4.1 s under the 500m voter CPU limit; the `00:57` wave coincided with readiness-probe timeouts (`delivery-btc`, `delivery-eth`, `quick-perp-ledger-1`, `quick-orders` EOF), Raft heartbeat misses across engine clusters, and TDengine `Query memory exhausted` causing two `marketdata-history` bar upsert retries. The manager also hit its 256Mi limit while processing the rollout PUT (exit 137 OOM kill at 01:45:52, second restart in 15 h), causing the 502 and repeated liveness-probe timeouts; the operator shared the same 256Mi/250m limits. Log volume was also dominated by ~35–40k per-batch projector lines and ~22k engine request lines per 8 h from health/metrics/peer log-tail probes.
  - **Snapshot phase spread:** added `matchengine_ledger_kit::bootstrap::snapshot_jitter` (stable FNV-1a phase over the cell instance prefix and voter id) and made `spawn_snapshot_timer` wait `interval + jitter` for its first tick and log `jitter_ms`; wired into the perp, options and delivery ledger binaries. The five timer-led quickstart cells now land at distinct phases (delivery-eth 1.65, options 15.07, perp 18.18, perp1 22.90, delivery-btc 25.40 min into the 30-minute interval) instead of firing together.
  - **CPU headroom:** raised quickstart ledger voter CPU limits from `500m` to `"2"` in `platform.yaml` and `delivery.yaml` (both spot ledgers, both perp ledgers, options ledger, both delivery ledgers) while keeping 50m requests; added `quickstart_ledger_voters_have_snapshot_cpu_headroom` covering all seven ledger CRs.
  - **Control-plane headroom:** raised `quickstart-manager` and `quickstart-operator` limits from 250m/256Mi to 500m/512Mi in `control-plane.yaml` (requests unchanged) and added `quickstart_control_plane_has_oom_and_throttle_headroom`; patched both live deployments before resuming the rollout so the manager no longer OOMs during catalog updates.
  - **Log hygiene:** excluded engine internal probe paths (`/health`, `/metrics`, `/pretrade/status`, `/console/api/node`, plus existing `/ready`) from the Actix access logger; spot and perp projectors now log per-batch progress at DEBUG while snapshot replacements remain INFO (`projection snapshot replaced`/`perp projection snapshot replaced`).
  - **Checks:** `shared` fmt/clippy/tests (28 ledger-kit + 19 service, including `snapshot_jitter_is_stable_bounded_and_spreads_cells`), `ledger` clippy + 177 lib tests, `perp_ledger` fmt/clippy + full `--locked` tests (170 unit + integration), `options_ledger` fmt/clippy + full `--locked` tests (98 unit + suites), `delivery_ledger` fmt/clippy + full `--locked` tests (70 unit + suites), `match_engine` fmt/clippy + 266 lib tests, `k8s_control_plane` fmt/clippy + 21 quickstart tests + kustomize renders, `check-docs.py`, `check-pins.py` and `git diff --check` pass.
  - **Docs/homepage:** set the `matchengine-raft` Cargo package homepage to `https://raymondshe.github.io/docs`, added the open-source demonstration statement to `README.md`/`README_CN.md` (purple span) and to the hero of `../docs/index.html` (`--violet`).
  - **Rollout and verification:** built and tagged `0.5.0-logreview1` images for `matchengine-raft` and all four ledgers. Raised the live manager/operator limits to 500m/512Mi after the initial attempt exposed the manager OOM kill (exit 137 at 256Mi), then updated all seven ledger CRs through the manager API to the new images with CPU limit `"2"`, rolled both spot projectors, both perp projectors and the options pricer, and upgraded all four engine shards through the manager API (`quick-spot`, `quick-perp`, `quick-options-270212`, `quick-delivery` all `Ready` at 100% rollout). Manager `/api/v1/health` reports `ready=true`, `errors=0` and operator `ok`; all ledger voters and all 12 engine voters run `0.5.0-logreview1`, all product CRs are `Ready`, manager restarts remain 0 after the resource fix, and post-rollout logs since 02:11:45 UTC contain no warnings or errors. Only the four static ledger/perp routers remain on `0.5.0-perfarch1` because their binary path is unaffected by these fixes.

- **2026-12-31 — Grid child-slice collision and managed-cancel dormancy repair (complete; rolled to OrbStack lab as ledger `0.5.0-69d5` then `0.5.0-69d6`; restored ladders on Grids #11 and #12).**
  - **Root cause:** pre-#69b snapshots could retain all child intents at slice 1 while the strategy record still had `next_slice = 1`. Resume and replenishment then tried the same deterministic `(strategy, level, slice)` ids, found the retained terminal intents, reported success without creating any new children, and left an `active` grid with zero working children. XAU/USD #12 and SPYI/USD #11 both reached `active` with zero children after pause/resume; GBP/USD #4 had the same legacy layout and was missing one replenishment (7 children for 8 non-dormant levels).
  - **Allocator repair:** added `next_grid_child_slice`, which scans every retained child intent of the strategy and returns the first slice above all of them. Placement before resume, replenishment after a fill, and explicit reconciliation now use that value, preventing deterministic id collision with historical children. `ReconcileGridChildren` advances and persists `next_slice` even when counters already match, so a legacy active-zero grid is fenced and repaired instead of being considered consistent.
  - **Counter invariant:** an active grid is underfilled when total working children are below either the recorded count or `grid_count` minus dormant levels. This intentionally uses the total rather than requiring one child per level, because a filled slice's replacement can live on an adjacent level and some levels can be legitimately empty. Tests cover legacy active-zero repair then resume, stale `next_slice` replenishment, duplicate slice scanning, and missing-child detection when the stored counter was already 7.
  - **Managed-cancel dormancy:** a fence can cancel an unsubmitted child before dispatch; that terminal rejection previously looked identical to a post-only rejection and left its level dormant. The terminal handler now suppresses dormant marking when the child has a pending cancel or a retained cancel outbox. Reconcile also clears legacy dormant marks when every retained rejected child at that level was a managed cancellation (has a cancel outbox), while leaving genuine post-only dormancy in place.
  - **Checks:** ledger fmt/clippy, **177** unit tests and the full `--locked` suite pass; documentation, pinned-image and whitespace checks pass. The BFF and terminal were unchanged from `0.5.0-69d4` and `0.5.0-69d3`; the existing guarded `POST /api/v1/grids/{strategy_id}/reconcile` action invokes the repaired command.
  - **Rollout and live verification:** both single-voter spot ledgers were rolled to `matchengine-ledger:0.5.0-69d5` and then `matchengine-ledger:0.5.0-69d6`, each Ready with its elected leader before reconciliation. Both grids were reconciled and resumed. At verification, SPYI/USD #11 was `active`, revision 11, with 6 ledger working children and 6 orders from the working endpoint (slices 26–31). XAU/USD #12 was `active`, revision 9, with 4 ledger working children and 4 open buys (slices 18–21). Its four sell rungs (levels 4–7) correctly remain dormant: live XAU/USD was about 3569 while the grid's range was 2043.85–2056.15, so its sell prices 2050.68–2054.78 are below market and post-only rejects them. The earlier empty-terminal state was the slice collision; the remaining #12 dormancy is genuine post-only behaviour, not missing bookkeeping. Ledger counts matched the working-order endpoint for both grids, and the terminal reads that endpoint.

- **2026-12-31 — Grid child-count reconciliation repair (complete; rolled to OrbStack lab as ledger/BFF `0.5.0-69d4`; repaired XAU/USD Grid #12 and #2).**
  - **Root cause:** both grids carried legacy `working_children`/`cancelled_qty` values from before child-terminal reconciliation was deployed. Grid #12's eight children were cancelled by engine events at 14:39 (ledger seq `118232543`–`118232964`), and Grid #2's four children were cancelled by its earlier close fence; in both cases the orders were terminal but the grid records still reported the old working counts. The current cancel handler would have fenced/decremented, but existing stale records were left untouched and could not be resumed/stopped normally.
  - **Fix:** appended `ReconcileGridChildren` after `UpdateGridRisk` (spot wire **v10** / snapshot **v14** unchanged) and wired it through the existing guarded `POST /api/v1/grids/{strategy_id}/reconcile` action. The deterministic ledger repair rebuilds `working_children` and the cancelled-quantity floor from retained child intents, fences an active grid with missing children (child-missing pause), finishes an existing pause/stop/close drain where possible, and acknowledges a resolved child-missing pause/halt only after the grid is paused with zero live children so the normal resume path can place a fresh ladder. It is idempotent, never places orders, and does not reconstruct historical fills/PnL. Added ledger tests for full cancellation, partial loss, undercount, legacy stopping drain, ownership, idempotency and resume-after-repair; added the BFF action mapping test and updated the API/ledger/BFF docs.
  - **Checks:** `ledger` fmt/clippy and full `--locked` suite (**172** unit tests); `order_system` fmt/clippy and `--locked` suite (**251** unit tests + drain, 2 ignored); API harness `--check-contract` (143 routes), `check-docs.py`, `check-pins.py` and `git diff --check` pass.
  - **Rollout and live repair:** both single-voter spot ledgers were upgraded first to `matchengine-ledger:0.5.0-69d4`, then the BFF to `matchengine-order-system:0.5.0-69d4`; all pods are Ready and manager health reports 17/17 CRD watches with the operator Lease held. Grid #12 now has `status=paused`, `revision=2`, `working_children=0`, `cancelled_qty=0.08`, no pending action or halt, and a second reconcile call is a no-op. Grid #2 has `working_children=0`, `cancelled_qty=0.04` and remains `stopping` for its residual 0.02 XAU because the existing close flow has no order to flatten inventory. A final scan of all six retained grids found ledger child counts matching actual working orders.

- **2026-12-31 — Trade-terminal header overflow fix (complete; rolled to OrbStack lab as terminal `0.5.0-69d3`).**
  - **Root cause:** the shared trade header packed the brand badge, duplicated Bid/Ask/Spread/Book-seq stats, an unconstrained delivery contract label and the right-side status/user controls into one non-wrapping flex row. Spot and Perpetual overflowed at intermediate desktop widths (for example 1180–1470 px), and Delivery also overflowed at 1600 px; the document gained a horizontal scroll rather than keeping the controls inside the right border.
  - **Fix:** added a trade-only header class and bounded the market selector/meta with ellipsis (190 px, 160 px at ≤1320 px). The duplicate stats now drop at ≤1700 px; at ≤1460 px the trade badge, help/debug buttons and extra tab padding are removed; a 1320 px breakpoint tightens the gap and selector cap. Grid, options, wallet and mobile layouts keep their existing rules, and all three trade views retain their live/feed/user/notification controls.
  - **Verification:** `npm run check`, **278** tests across 47 files and `npm run build` pass. Local and deployed headless width sweeps (`1920`, `1700/1701`, `1600`, `1470`, `1460/1461`, `1440`, `1366`, `1320`, `1280`, `1180`, `1100`, `1024`, `980`, `768`, `390`) report no horizontal overflow or out-of-bounds header children; 1440 px renders for Spot, Perpetual and Delivery show the condensed 58 px header correctly.
  - **Rollout:** rebuilt the terminal only and rolled it through the manager public API as `matchengine-trading-terminal:0.5.0-69d3`; the terminal reports Ready with the final bundle `index-Dn3JGJTz.js`. Ledger/BFF images and the #69d protocol code were unchanged.

- **2026-12-31 — #69d spot grid private-stream frames and post-stream terminal controls (complete; rolled to OrbStack lab as ledger/BFF `0.5.0-69d1` and terminal `0.5.0-69d2`).**
  - **Ledger risk command:** appended `UpdateGridRisk` at the end of `LedgerCommand` without changing spot wire **v10** or snapshot **v14**. For TP and SL, `Option<Option<i128>>` distinguishes omitted (`None`), clear (`Some(None)`) and set (`Some(Some(raw))`); range action follows the same shape with pause/close codes. The ledger rechecks ownership, exact `expected_revision`, live `armed`/`active` state, positive tick-aligned levels, long/short orientation against the reference or armed trigger, replicated fingerprint and changed TP/SL bucket caps (excluding self), and treats an unchanged edit as an idempotent no-op. Added state tests for revision/clear/idempotency, invalid input/state/caps and a postcard round-trip preserving both double-option forms; documented the all-voters-before-producer rollout in `ledger/README.md`.
  - **BFF projection and route:** added `order_system/src/grid_stream.rs`, a shared `GridStreamHub` with one adaptive ledger-list watcher per `(target,user)` (1→5 s backoff, immediate wake from matching `EventHub` pages), 30 s idle retention, a 512-frame replay ring and an opt-in `grid=1` subscription on the existing desk socket. `grid_limit` bounds replay and `afterSeq` is the grid cursor; fresh connections get `GRID_SNAPSHOT`, changed grids produce cursor-bearing `GRID_UPDATE` plus changed `GRID_ALERT` frames, and stale/trimmed/out-of-range cursors or replica/process changes produce lowercase `resync` frames carrying `grid_gap`/`grid_trimmed`, followed by a fresh snapshot. Spot MVP alerts cover `pending_action`, `close_blocked`, `drain`, `failed`, `risk_exit` and `dormant`; added `order_private_grid_{accounts,subscribers,polls_total,frames_total}` metrics and socket cleanup. Added `PATCH /api/v1/grids/{strategy_id}` with the `X-Demo-Action` guard, required `expected_revision`, omitted-vs-explicit-null risk fields, tick/orientation validation before dispatch, and the additive start-trigger fields on grid JSON. Tests cover snapshot policy/target/alerts, update/alert/backfill/resync sequencing, policy replacement, cadence, query parsing, omitted-vs-null bodies and metrics.
  - **Terminal:** the Grid workspace now consumes the dedicated stream (`grid=1&grid_limit=500`) with cursor reconnect, a ready state on caught-up valid-cursor resumes, `resync` cursor clearing and a fresh-snapshot requirement; list and alerts patch in place, selected detail refreshes are scoped and single-flight, and REST remains the disconnected fallback/reconciliation. The detail panel adds a revisioned TP/SL/range editor with exact-decimal tick/orientation validation, explicit clears, expected-revision saves and protection for an in-progress draft while syncing untouched drafts from stream updates. Strategy cards/detail show drain/close status and alerts, retain transfer history and exact price formatting. Added tests for snapshot/update list application, alert grouping/upsert/clear, drain status, risk validation/clear bodies, PATCH request shape and untouched-field helpers.
  - **Docs and contracts:** updated `docs/API_REFERENCE.md` with the PATCH route and the full grid-socket protocol (opt-in query, frame fields, alert scope, process-local cursor, resync ordering, metrics), route manifest to **143** routes (125 implemented / 12 planned / 6 excluded / 0 unowned), API harness self-test expectations, READMEs, `TODO.md`, the grid functional/architecture/implementation-plan docs, `ledger/README.md`, `order_system/README.md`, `trading_terminal/README.md`, `docs/TESTING.md` and the API functional test plan.
  - **Checks:** `ledger` fmt/clippy, **168** unit tests and the full `--locked` suite; `order_system` fmt/clippy, **250** unit tests (+2 env-gated ignored) and the drain integration test; `trading_terminal` `npm run check`, **278** tests across 47 files and `npm run build`; `tests/api` **135** lib tests and `--check-contract` (143 routes); `python3 scripts/check-docs.py`, `python3 scripts/check-pins.py` and `git diff --check` pass.
  - **Live OrbStack rollout:** built and tagged `matchengine-ledger:0.5.0-69d1`, `matchengine-order-system:0.5.0-69d1` and `matchengine-trading-terminal:0.5.0-69d1`; upgraded both single-voter spot ledgers through the manager public API and confirmed both Ready with elected leaders and targets open before rolling the new BFF. Then upgraded `quick-orders` and rolled the terminal again as `matchengine-trading-terminal:0.5.0-69d2` to include the final draft-sync fix. All targeted pods use the new images and report Ready; static routers/projectors and unchanged perp/options/delivery ledgers remained on their previous images, and the operator-rendered spot dispatchers moved with the ledger image.
  - **Deployed verification:** manager health reports 17/17 CRD watches, the operator holds its Lease and BFF `/health` is ok. Live desk-socket checks connected with `grid=1`, received `GRID_SNAPSHOT` with policy/target/two grids, resumed a retained cursor without frames, received `grid_trimmed` (stale cursor) and `grid_gap` (ahead cursor) resyncs each followed by a fresh `GRID_SNAPSHOT`, and a no-op `PATCH` returned HTTP 200 with unchanged revision/updated sequence; `/transfers` returned the two expected rows and `/metrics` exposed the new grid counters. The served terminal bundle contains the final `index-CQBux4Ud.js`; a headless render confirmed **Live grid stream**, both Grid cards, and the active strategy detail with the TP/SL/range editor, exact fields, orders and transfer tab.

- **2026-12-31 — Performance/architecture review remediation (complete code pass; rolled to OrbStack lab as `0.5.0-perfarch1`).**
  - **Engine (report findings 6, 7, 18):** added an incrementally maintained live-order sequence index and lazy cursor-based submission trimming (removing the O(book + window) per-placement scan), configurable sender/build/install snapshot size enforcement (`StorageConfig::max_snapshot_bytes`, `MATCHENGINE_MAX_SNAPSHOT_BYTES`, `--max-snapshot-bytes`), indexed trailing-stop reference updates, and non-pegged BBO capture per peg pass. Added tests plus a 300k-live-order `apply_path --submission` bench mode.
  - **Ledgers/grid/projection (findings 1, 2, 8, 11–16):** projection resync now uses a resumable 4 MiB-chunked RPC with an off-lock encoded snapshot cache; spot/perp/delivery snapshot capture uses copy-on-write state; grid fills compute per-level child counts in one pass, grid candidates use an ordered range scan, observer decisions are submitted in bounded Raft batches, transfer idempotency receipts are durable in snapshot v14 independent of the bounded audit ring, empty terminal grids are pruned, and projector row writes are pipelined in bounded chunks. Spot snapshot pins moved to v14 in manifests/docs.
  - **BFF/market data/control plane/terminal (findings 3–5, 9, 10, 17, 19, 20):** BFF enriches event owners with bounded concurrent lookups and bounded owner-page amend recovery, uses bounded book reads, pools PostgreSQL history connections with SQL keyset pagination, and retires idle event targets; market-data follows Kubernetes list pagination and bounds seconds-range `/bars`/`/klines` queries; the operator fences in-flight reconciles with Lease ownership, observes catalog pods concurrently, and reuses one HTTP client; terminal chart updates are dirty-checked/incremental and grid detail reads are tab-scoped and single-flight.
  - **Remaining follow-ups:** projection payload/delta capture still runs inside ledger `apply` (finding 11; moving it to an external log/WAL tailer is an architectural change), and grid fill shape reconstruction still scans the retained order map once per fill (finding 2’s persistent per-level index remains).
  - **Checks:** engine fmt/clippy/266 lib tests/`apply_path --check`; ledger fmt/clippy/164 lib tests, projection and client-redirect integration tests; perp fmt/clippy/170 lib tests and projection RPC integration; delivery/shared clippy and shared 19 tests; order-system 245 unit + drain tests and clippy/check; market-data 283 tests (3 ignored) and clippy; operator 480 lib + integration suites, Rust 1.95 check and four kustomize renders; terminal check/47 test files/273 tests/build; `check-docs.py`, `check-pins.py`, and `git diff --check`.
  - **Live OrbStack rollout:** built and retagged eight changed service images as `0.5.0-perfarch1`; upgraded manager/operator and static spot/perp projectors/routers via Kubernetes rollout, and upgraded engine shards, spot/perp/delivery ledgers, order BFF, market-data services and terminal through the manager public API (spot ledger release now wire 10 / snapshot 14). All product CRs reached Ready, all pods were Ready, manager health reported 17/17 CRD watches and a live operator Lease, BFF `/health`, `/book`, `/grids`, `/perp/positions` and `/events` returned 200, and all four spot/perp projector checkpoints advanced after rollout. The options ledger image was left unchanged because none of its code paths were modified.

- **2026-12-31 — #69g Binance-style Grid terminal parity (complete; dedicated GRID_* stream frames remain #69d).**
  - **Ledger/BFF detail reads:** added the additive `ListGridTransfers` gRPC RPC (client redirect support + state query over chronological transfer rows) and moved deterministic child order/hold id helpers plus exact ladder layout into `ledger::grid` (with stricter namespace decoding rejecting manual hashed ids). Extended the BFF grid projection with `cancelled_qty`/`last_decision_id` and added scoped routes `GET /api/v1/grids/{strategy_id}`, `/levels`, `/orders`, `/fills`, `/pnl` and `/transfers`: managed child orders filter/paginate by level/side/state; fills map the PostgreSQL projection filtered to grid child ids with per-fill replay PnL; PnL reports realized/unrealized/total/gross, fees, funding, matched cycles, inventory and average entry using the activation reference cost basis, projected fills and live book mid/optional mark; transfers are newest-first separate from PnL. Updated the public route manifest to 142 routes (125 implemented / 11 planned `/api/v1/grids*` / 6 excluded) and `docs/API_REFERENCE.md`.
  - **Terminal workspace:** `GridPriceChart` now renders draggable, tick-snapped Lower/Upper range handles (pointer + arrow-key nudge with band-collision clamps), exposes a recent-6h **Fit** control and keeps the grid/TP/SL overlays; `GridPage` feeds handle edits back to the ticket inputs. Strategy cards expose a **Details** view (`GridDetailPanel.tsx`) with summary/fingerprint/pending action, a **Ladder** tab, working/all/terminal **Orders**, **Fills** (time/level/side/price/qty/notional/fee/realized PnL), **PnL** cards/metrics and **Transfers** history, with cursor load-more and exact-decimal formatting. Fund transfers reuse a generated `client_transfer_id` across retries; the workspace listens to the existing private desk stream (`useGridStream.ts`) and coalesces order/asset/resync frames into live list/detail refreshes while showing Live stream vs Polling fallback and slowing the fallback poll to 15s. Extracted product-agnostic shared bot widgets (`components/bots/BotWidgets.tsx`: status pill, range meter, metric grid, empty state, product labels for spot/perpetual/delivery) used by the Grid workspace.
  - **Docs/tests:** updated `TODO.md`, `README.md`/`README_CN.md`, `trading_terminal/README.md`, `docs/API_REFERENCE.md`, the Grid implementation plan and the API functional test plan route counts. Added tests for ledger child/ladder helpers and transfer history, BFF order/level/transfer projection and fee-aware PnL replay, terminal range snapping/clamping/nudging, live frame filter, order labels, transfer ids and shared bot product labels, plus an RPC leader-redirect test.
  - **Snapshot migration:** decoding v12 grid records now reconstructs the initial spot base inventory (`quantity_per_grid` × sell levels from the activation reference) instead of defaulting `filled_qty` to `initial_position`, so pre-existing grids upgraded to snapshot v13 report the same inventory/fill accounting as newly created grids.
  - **Checks:** `ledger` fmt/clippy and full `--locked` tests (154 unit + integration incl. grid observer/client redirect), `order_system` fmt/clippy and `--locked` tests (232 unit + drain), `trading_terminal` `npm run check`/`npm test`/`npm run build`, `tests/api` full lib tests and `--check-contract` (142 routes: 125 implemented / 11 planned / 6 excluded), `check-docs.py`, `check-pins.py` and `git diff --check` pass.
  - **Live OrbStack rollout:** built fresh grid images, updated both spot ledger CRs through the manager API to `matchengine-ledger:0.5.0-grid2` (wire v10 / snapshot v13; v12 snapshots migrated on restart), upgraded the BFF, perp/options/delivery ledgers and static routers/projectors/pricer to `:0.5.0-grid1`, and upgraded `TradingTerminal/quick-terminal` to `matchengine-trading-terminal:0.5.0-grid2` via the manager API. All managed CRs reported Ready, 41 grid-image pods were Running/Ready, projector checkpoints advanced (`quick-spot-ledger` 67761895 / `quick-spot-ledger-1` 118542808), and recent logs had no errors. Live evaluation on grid #3 verified a level-3 buy fill replenished a sell child at level 4, the fill appeared in `/fills` with projected PnL, `/pnl` showed inventory/average entry/unrealized PnL, add/take transfers appeared newest-first in `/transfers`, and the terminal Grid workspace loaded details/transfers, showed the live stream, and keyboard-nudged the lower range handle by one tick into the ticket input.

- **2026-12-31 — #69b/#69c grid spot fill lifecycle, admission controls and observer (complete; #69g partial remains).**
  - **Spot fill hook/child lifecycle (#69b):** `settle_fill`/`apply_spot_posting` now settle strategy-owned orders on strategy accounts and atomically emit at most one adjacent opposite child hold/intent/outbox per filled slice. Added persisted `filled_qty`/`cancelled_qty`/`dormant_levels`/`pending_action`/decision metadata/fingerprint fields; fee/lot-rounded replenishment and replenishment-child sizing, partial-fill slice keys, post-only rejection marking levels dormant, managed-child `grid_managed_order` protection for manual cancel/amend, external child-cancel `child_missing` fence and drain-to-paused, cancelled-quantity accounting, max-orders/entries-budget replenishment `pending_action` + fence (with opposite-side metadata and pre/post-fence ordering so a draining fill cannot reopen a paused grid), and batch-journal rollback for grid strategy/hold/outbox traffic state. Snapshot v12->v13 migration defaults new fields; wire bumps v9->v10.
  - **Observer/admission (#69c):** added `GridDecisionCandidates` read RPC + paged candidate rows, `ApplyGridObservationWithEvidence`, grid-core TP/SL level checks + spot initial-inventory accounting + range-action gating, replicated admission policy fields/command (`max_grids_per_symbol`, fingerprint/trigger/TP-SL bucket caps, per-user/per-symbol child budgets, `reserved_risk_slots`, `entries_enabled`), dispatcher outbox traffic-class ordering/reservation (`risk`/`manual` before `grid_ladder`), and stateless `grid-observer` module/binary reading observation JSON with deterministic decision IDs, source/epoch/revision staleness checks, idempotent duplicate replay and risk exits still active under the entry kill switch.
  - **API/docs/tests:** exposed grid `filled_qty`/`dormant_levels`/`pending_action`/fingerprint and extended BFF policy/create-trigger fields; `/api/v1/grids` policy/cap errors include `grid_crowded`/`grid_managed_order`; updated quickstart ledger release to wire v10/snapshot v13 and docs/README/API reference. Added state tests for fill fee/lot replenishment with replay and canonical round-trip, post-only dormant/managed-order guards, external cancel drain, replenishment budget and bound-violation fences, activation out-of-range/over-budget pending failures, independent TP/SL bucket caps and admission-cap validation, evidence observation validation/replay, draining-fill pause ordering, immediate paused-grid stop drain, admission buckets/budgets/traffic claim reservation, fenced-unbound claim drain and engine-page rollback; added `grid-observer` integration test for armed trigger activation, entry kill switch, duplicate observation, and TP/SL exit under kill switch.
  - **Checks:** `ledger` fmt/clippy and full `--locked` test suite (151 unit + integration including `grid_observer.rs`), `grid-core` fmt/clippy and `--locked` tests (29 unit + 4 property), `order_system` fmt/clippy and `--locked` tests (230 unit + drain), `k8s_control_plane` fmt/clippy and `--locked` tests (474 lib + 19 quickstart + integration), all four kustomize renders, Rust 1.95 checks for `grid-core` and `k8s_control_plane`, `scripts/check-docs.py`, `scripts/check-pins.py` and `git diff --check` all pass.

- **2026-12-31 — #68b Track B semantic and recovery assurance (complete).**
  - **Delivery settlement/recovery coverage:** added `delivery_ledger/tests/semantic_recovery.rs` for HTTP mark failures, unhealthy/under-sampled settlement windows, fail-closed behavior before recovery, exact once-only settlement with position/record assertions, static fallback only after the mark source fails, restarted-worker adoption of the replicated settlement, and snapshot restart preserving an exclusive replicated outbox lease. Added delivery state tests for lease renewal/expiry/canonical roundtrip and a randomized 300-step place/bind/fill/cancel lifecycle asserting conservation and canonical hash invariants.
  - **Options source-fault coverage:** added `expiry_worker_rejects_unhealthy_http_sources_then_settles_from_quorum` covering HTTP 503, malformed JSON, stale timestamps, outlier quorum filtering, fail-closed expiry-halt behavior, exact settlement payouts and restarted-worker adoption; added a randomized 250-step options place/bind/fill/cancel invariant test with canonical roundtrip checks.
  - **Perp invariant coverage:** added `randomized_margin_fills_and_rejects_preserve_conservation_invariants` over 300 seeded place/fill/reject steps with canonical roundtrip hash assertions; existing mark-source failure, funding, liquidation/ADL and deterministic replay tests remain the product-formula evidence.
  - **Documentation:** mapped report items T-001–T-014 to existing/new engine, ledger and worker tests in `docs/API_FUNCTIONAL_TEST_PLAN.md` §10, documented the Track B suite in `docs/TESTING.md`, and closed #68b in `TODO.md` while keeping Track A/Track B assurance boundaries explicit.
  - **Checks:** delivery and options fmt/clippy/full `--locked` tests pass including the new fault/recovery cases; perp fmt/clippy and `--locked` tests pass (one existing timing-sensitive `ten_cells_hundred_targets_keep_page_routing_flat` test was rerun without parallel build load); `check-docs.py`, `check-pins.py` and `git diff --check` pass.

- **2026-12-31 — Quickstart XAU/USD reference mark source made durable (`reports/quickstart-xauusd-missing-mark-source.md`).**
  - **Catalog fix:** added `quick-xau-index` ConfigMap/Deployment/Service to `deploy/quickstart/platform.yaml` on port 24831 (inline `feed.py` polling api.gold-api.com with CNBC fallback, `/v1/mark/<instrument>`, readiness/liveness probes, `XAU_FALLBACK_PRICE=3565`), added the `xauusd` mark source (`instrument: 26`) to both `quickstart-marketdata` and `quickstart-marketdata-history`, added the `quickstart-marketdata-xau-mark` egress NetworkPolicy, and included `quick-xau-index` in the quickstart rollout wait list.
  - **Tests and live verification:** added `quickstart_xau_market_price_source_is_wired` covering rendered market-data config/args, ConfigMap feed contract/no synthesis, Deployment/Service wiring, rollout wait and NetworkPolicy. Applied the repo ConfigMap/Deployment/Service and NetworkPolicy to the live cluster; both MarketDataService CRs already carry the xauusd source and their Deployments pass `--mark-url xauusd:26:http://quick-xau-index.match-quickstart.svc.cluster.local:24831`; `/v1/mark/26` and `/healthz` return a healthy gold-api quote. Local `k8s_control_plane` fmt/clippy/quickstart tests, kustomize renders, `check-docs.py`, `check-pins.py` and `git diff --check` pass.

- **2026-12-31 — BFF historical queries migrated to PostgreSQL history projections (spot + perp).**
  - **Spot ledger history:** added migration `0002_history.sql` (`spot_order_history`, `spot_fills`) and extended `ProjectionDelta` with append-only `order_history` and fill legs. The state machine captures every order touch (including the final row at retention prune) and records taker/maker fill legs with exact fees, fee assets, client order ids, trade ids and taker intake time; placement-batch rollback reconciles history rows away. The spot projector writes the history rows in the same checkpoint transaction and merges retained snapshot orders into history without deleting earlier rows.
  - **Perp ledger history:** added an independent perp projection feed (`ProjectionFeed` RPC + client), `PerpState` history delta capture (orders, fills, bridge transfers, terminal-retention snapshots), migration `perp_0001_history.sql` with `perp_*` journal/checkpoint/history tables, and `perp-projector` binary (`perp_ledger/src/bin/perp-projector.rs`) plus Docker image wiring. The projector uses the same advisory-lock/idempotency/checkpoint contract; snapshot resync keeps append-only fills/transfers.
  - **BFF read path:** added `ProjectionHistoryStore` (`--projection-database-url` / `PROJECTION_DATABASE_URL`) and route-aware stream selection (shard `projectionStream` override or first DNS label of the endpoint). `/api/v3/allOrders`, `/api/v3/myTrades`, `/fapi/v1/allOrders`, `/fapi/v1/userTrades` and `/fapi/v1/income` read PostgreSQL history when configured and keep the retained ledger/engine paths as fallback. Spot cumulative quote quantity sums projected fill notional; perp userTrades/income replay realized PnL over projected fills in event order; income maps projected completed transfers. `OrderSystem.spec.projectionDatabaseSecret` renders `PROJECTION_DATABASE_URL` from a Secret; quickstart deploys perp projectors, admits order-system pods to PostgreSQL, and runs one projector per spot/perp shard.
  - **Tests and checks:** added state/delta tests for history capture, rollback and retention prune, perp projection/feed/client/projector tests, PostgreSQL integration tests for spot/perp history schemas and BFF store queries (optional `PROJECTOR_TEST_POSTGRES_URL`), quickstart manifest/policy assertions, and BFF mapping tests. Ledger, perp-ledger, order-system and control-plane fmt/clippy/full tests pass (including live PostgreSQL integration); Rust 1.95 checks, the four kustomize renders, `check-docs.py`, `check-pins.py` and `git diff --check` pass.
  - **Live OrbStack rollout:** built `0.5.0-history1` images for control plane, spot ledger, perp ledger and order system. Rolled `quickstart-manager`/`quickstart-operator`; upgraded both spot and perp ledger services through the manager upgrade APIs; applied/rolled four raw projector Deployments; updated `OrderSystem/quick-orders` through the manager API with the new image and `projectionDatabaseSecret: quickstart-postgres`; applied the PostgreSQL NetworkPolicy rule for `match-order-system`. All four projectors reached Ready (checkpoints advancing: spot `67676115`/`118210860`, perp `29331501`/`19312053`); live `allOrders`/`myTrades`/`userTrades`/`income` returned projected rows with 200, including exact `orderId`, cursor page continuation and completed `TRANSFER` income. Historical rows written before the projectors started still require the #38b journal rebuild/backfill; #38b–#38e/#39c remain open.

- **2026-12-31 — Fix spot ledger fill dedupe collision across targets (report `spot-ledger-fillkey-cross-target-collision`).**
  - **Root cause/fix:** `FillKey` is now `(target, engine_id, log_index, ordinal)` instead of `(engine_id, log_index, ordinal)`; `settle_fill` validates the event target against both orders, and `ApplyEngineEvents`/`ApplySpotPostings`/direct `SettleFill`/`SettleBatch` all key `seen_fills` and the per-page duplicate set by the target-scoped key. Wire bumps v8→v9 and snapshot v11→v12; loading a v11 snapshot drops unscoped legacy `seen_fills` keys while preserving cursors/orders/balances.
  - **Router fail-closed:** the multi-shard spot router now latches the replicated close-only gate once (with shard/page/error code in the reason) on any deterministic ledger rejection (including a conflicting `duplicate_event`) instead of retrying the same rejected page forever; identical-payload replays remain idempotent/skipped at the ledger.
  - **Tests:** added engine-event and spot-posting regression tests for two targets sharing `engineId: 0` and the same event id, same-target replay idempotency, conflicting-payload rejection, v11 snapshot migration coverage, and router fatal-rejection close-only coverage; updated all ledger fixtures/benches and version badges/manifests.
  - **Live OrbStack recovery and rollout:** built `matchengine-ledger:0.5.0-fillkey1`, updated both spot ledger CRs through the manager API (image + wire v9/snapshot v12), and rolled the coupled clients (order-system, perp/options/delivery ledgers + bridges, spot routers, projectors) to `0.5.0-fillkey1` via manager upgrade APIs and static Deployment image updates. On restart the v11 snapshots migrated cleanly; target `6` cursors advanced from `73`/`185` to `7377` and then followed live traffic (`7416`), router-6 duplicate-event loops stopped, XAU/USD orders `85`/`86` report `FILLED`/`executedQty=1`, bridges returned `pending=0`/no wire-v9 errors, and the PostgreSQL projectors kept advancing with zero duplicate journal keys.

- **2026-12-31 — #38a PostgreSQL schema/migrations and ledger projector batch/checkpoint (complete).**
  - **Ledger projection feed:** `LedgerState` records touched-row deltas per applied sequence when projection capture is enabled; the state machine exposes the additive `ProjectionFeed` gRPC read with a bounded in-memory journal and full-snapshot resync when a checkpoint is outside the journal window. `LedgerClient::projection_feed` follows leader redirects. A placement-batch rollback now reconciles the entries emitted inside that batch to the restored rows (preserving per-entry seq/ok/payloads), so rolled-back sub-commands cannot leave phantom projected orders, holds or outbox rows. `ProjectionFeed` pages are bounded by both entry count and a 32 MiB soft byte budget (one oversized entry still makes progress), and the ledger gRPC server enforces the same 64 MiB encode/decode limit as the client so large pages and snapshots do not hit tonic's 4 MiB default.
  - **Schema and projector:** `ledger/migrations/0001_initial.sql` creates `ledger_journal`, `ledger_entries`, `account_balances`, `holds`, `ledger_orders`, `order_intents`, `dispatch_outbox`, `projector_checkpoint`, downstream `outbox` and `reconciliation_breaks` with exact `NUMERIC(39,18)` amounts/`NUMERIC(39,0)` ids; added the `projector` binary with embedded migration runner, advisory-lock transaction batching, `(stream, ledger_seq, entry_no)` idempotency, payload-hash conflict rejection, checkpoint re-read for concurrent/retried pages, full snapshot replacement and reconnect/poll loop. Snapshot resync replaces the current-state tables and advances the checkpoint; `ledger_journal`/`ledger_entries` remain the append-only record of received entries and can have a sequence gap up to the snapshot sequence until #38b journal rebuild.
  - **Tests and lab wiring:** unit tests cover deltas, snapshot fold, feed page planning/byte-budget/eviction, projector planning/locks/transcoders and gRPC feed; an env-gated PostgreSQL integration test verifies atomic idempotent projection, exact decimals, rolled-back placement batches, replay payload conflicts and snapshot resync on an existing stream; single-node tests cover a >4 MiB `ProjectionFeed` response; quickstart adds a digest-pinned lab PostgreSQL PVC/Service/NetworkPolicy/Secret plus one projector Deployment per spot shard. Added `ProjectionFeed` proto, migrations to both ledger Dockerfiles, quickstart tests and docs updates.
  - **Live OrbStack rollout and verification:** built `matchengine-ledger:0.5.0` (local tag `0.5.0-projection2`) with the projector binary/migrations, rolled `quick-spot-ledger` and `quick-spot-ledger-1` through the manager upgrade API, and applied `deploy/quickstart/postgres.yaml`. Both projectors reached Ready, initial full snapshots projected and tailing caught up on both streams; PostgreSQL row counts matched live ledger stats (`quick-spot-ledger`: 80 accounts, 118 holds, 100,118 orders/intents, 6,848 outbox rows); two fresh deposits appeared once in `ledger_journal`/`ledger_entries`; a projector pod restart resumed from the persisted checkpoint (67607450) and applied new entries with zero duplicate `(stream, ledger_seq, entry_no)` keys; exact `NUMERIC(39,18)` balances matched ledger deltas. A follow-up rollout of `matchengine-ledger:0.5.0-projection3` replaced both spot ledger shards and projectors with the rollback-reconciliation, server-side gRPC message-limit and byte-bounded feed fixes; both projectors stayed Ready and kept advancing (`projector_checkpoint.projected_seq` 67633924 and 118000293). Local checks passed: ledger fmt/clippy/tests (including PostgreSQL integration against the live quickstart database), k8s_control_plane fmt/clippy/full tests, Rust 1.95 checks, kustomize quickstart/deploy renders, `check-docs.py`, `check-pins.py` and `git diff --check`.

- **2026-12-30 — Grid trading architecture diagram (Archify, dark-mode SVG).**
  - Authored an Archify architecture diagram following the Option C product-ledger-native design in `docs/grid/GRID_TRADING_ARCHITECTURE.md`: native grid API/terminal, stateless order-system BFF, spot/perp/delivery ledger cells with strategy accounts and grid state, existing dispatchers/engines/ingestors sharing the atomic fill path through `grid-core`, stateless `grid-observer` with public last/mark observations, and the control plane. Exported the dark-mode static SVG `docs/grid/grid-trading-architecture.svg` and interactive Viewer `docs/grid/grid-trading-architecture.html`; embedded both with captions and links in `README.md` and `README_CN.md`.

- **2026-12-30 — OrbStack six-hour log audit: mixed-version rollout, spot-router close-only, and terminal proxy buffering fixes.**
  - **Findings:** the lab ran 0.0.41 perp/options/delivery workers against the 0.5.0 spot ledger (wire v8), producing 1,340+ bridge reconciliation warnings and a stuck delivery transfer against `unsupported ledger wire version 7`. `quick-spot-router-1` logged `router could not resolve engine sequence 3909678 within the grace window` at 04:03 UTC, halted without publishing the replicated close-only gate, and left target 1's ledger cursor frozen at `3909122`. `quick-terminal` nginx logged 33 `buffered to a temporary file` warnings in 30 minutes for 230 KiB `/options/v1/overview` polls. TDengine query-memory exhaustion and external mark-feed failures during the window were transient environment pressure and recovered after image builds/reconnects.
  - **Spot router:** added `SpotRouterLedger` for deterministic tests and split transient shard-read errors from unbound engine sequences; shard-read errors now back off and retry instead of latching close-only. Close-only publication is retained until every shard acknowledges `SetTargetStatus`, retrying failed shards from `tick()` with the same failure-log cadence, and reports `close_only_publishes`/`close_only_publish_failures` counters. Added retry and transient-read unit tests.
  - **Bridge logging and manifests:** bridge reconciliation warnings now include the full `anyhow` cause chain (`error_chain`) with a unit test; quickstart spot `LedgerService` manifests declare the current wire v8 / snapshot v11 release.
  - **Terminal nginx:** configured 16 KiB/32x16 KiB proxy buffers and `proxy_max_temp_file_size 0` so large API responses stay in memory; verified a 230 KB `/options/v1/overview` response with no temp-file warnings.
  - **Lab rollout and verification:** rebuilt 0.5.0 images and rolled manager/operator, order system, market data, ledgers, bridges/workers, routers/pricer, all four engine shards and the terminal. `quick-spot-router-1` resumed from cursor `3909122` and caught up to live engine logs with no close-only/halt warnings; bridge reconciliation reached `pending=0` with no wire-version errors; all pods and CR statuses reached Ready on 0.5.0. Local checks passed: ledger and shared fmt/clippy/unit/integration tests, k8s quickstart/full tests and 1.95 check, terminal check/tests/build, nginx config test, `check-docs.py`, `check-pins.py` and `git diff --check`.

- **2026-12-30 — #69g Grid terminal Binance-style redesign (first pass; remaining parity open as #69g/#69d).**
  - **Priority evaluation:** after direct UX feedback against the Binance Spot Grid terminal, the
    terminal redesign was elevated into the ranked queue as P1 **#69g** (rank 10), behind the
    correctness gates #69b/#69c and ahead of the P2 Grid stream/control/assurance items.
  - **Workspace redesign:** replaced the raw grid form/card stack in
    `trading_terminal/src/components/grid/GridPage.tsx` with a Binance-style two-column workspace:
    market hero and target selector, chart panel with pair/price/24h stats, numbered create
    ticket (Price Range + Auto fill, Number of Grids with slider and arithmetic badge, Order Size,
    collapsible Advanced TP/SL/range exit, sticky-style Create Grid action), filterable My Grids
    portfolio with range visualisation and lifecycle actions, and expandable funds table +
    add/take transfer controls.
  - **Chart and preview reuse:** added `GridPriceChart.tsx` on the shared `lightweight-charts`
    stack, reusing terminal price-format/time-axis helpers; it loads `/md/klines` 5m history,
    focuses recent bars, overlays lower/upper/reference/grid/TP/SL price lines with autoscale, and
    falls back to an exact-decimal ladder preview when history is unavailable. Added pure helpers
    in `lib/grid.ts` for arithmetic ladder preview/indicative fee-buffered profit, exact notional,
    range markers, kline parsing/24h stats and live status filtering, with unit tests.
  - **Verification and rollout:** `npm run check`, `npm test` (grid suite expanded to 10 tests) and
    `npm run build` pass; rebuilt `matchengine-trading-terminal:0.5.0` and rolled
    `quick-terminal` through manager `POST /api/v1/trading-terminals/quick-terminal/upgrade`
    (`Ready` 1/1), visually verified against the live OrbStack quickstart ledger/BFF and the
    Binance reference tab. Captured the live GBP/USD workspace as
    `docs/grid/trading-terminal-grid.png` and embedded it in `README.md`, `README_CN.md` and
    `trading_terminal/README.md`. Remaining parity is tracked under #69g (interactive chart
    ranges, per-strategy detail with orders/fills/PnL, transfer history, reusable bot widgets
    across spot/perp/delivery) and #69d (WS-first grid updates).

- **2026-12-30 — #69a Grid trading design and MVP foundation (complete; open follow-ups #69b–#69f).**
  - **Design records:** produced the Grid trading functional specification, architecture
    comparison (Option C — product-ledger-native strategy sub-accounts with pure deterministic
    `grid-core`, Option A/B/D rejected), decision record D1–D14 and MVP-first implementation plan
    under `docs/grid/`; scope covers spot/perp/delivery with existing spot targets GBP/USD and
    SPYI/USD as the MVP demo targets.
  - **`grid-core/` crate:** added the standalone pure state machine (18-scale checked `Fixed`
    arithmetic, deterministic keys, arithmetic/geometric level generation, plan/fill/observation/
    transfer/fence/resume/required-reserve transitions, spot + optional ForEx product support,
    property/reference-model tests, GBP/USD `spot_demo` example), with CI format/clippy/test and
    Rust 1.95 steps.
  - **Spot ledger:** added `AccountOwner::Strategy` sub-accounts, append-only grid commands
    (`CreateGrid`/`FenceGrid`/`ResumeGrid`/`ApplyGridObservation`/`TransferStrategyFund`/
    `SetGridPolicy`/`PauseAllGrids`), `ListGrids` gRPC read, strategy holds and ownership checks,
    replicated policy, user-owned shard routing, per-strategy engine symbol id, snapshot **v11**
    (wire **v8**) with v10→v11 migration; GBP/USD ledger state-machine tests, live add/take
    funds, `spot_grid_lab` example and `scripts/demo-spot-grid.sh`.
  - **BFF and docs:** added target-aware `/api/v1/grids` routes (list/create/policy/action/funds)
    with symbol-config tick/lot/assets, book-derived create suggestions, typed grid errors and
    route documentation/manifest updates (136 routes: 125 implemented / 5 planned / 6 excluded).
  - **Terminal:** added the Spot Grid workspace (`?view=grid`, `GridPage`, `lib/grid.ts`,
    view/session/persistence wiring) with target selector (GBP/USD, SPYI/USD), target-driven
    tick/lot validation, suggested defaults, grid cards, lifecycle actions, funds table and live
    add/take funds; added grid validation/navigation tests.
  - **Packaging, rollout and verification:** bumped all component versions and quickstart image
    tags to **0.5.0**, updated Docker build inputs for `grid-core`, deployed `0.5.0` ledger,
    order-system and terminal images through the manager API on OrbStack `match-quickstart`, and
    created a live GBP/USD grid (`strategy_id 4`, 8 post-only children resting on the `gbpusd`
    book, 30.76 GBP / 39.94 USD held) while confirming SPYI/USD target metadata (`0.01` tick,
    `1` lot). Updated READMEs to five product services with Grid design/implementation status.
  - **Open follow-ups:** #69b fill-driven replenishment/child lifecycle, #69c grid observer and
    traffic/concentration controls, #69d private-stream grid frames and terminal polish, #69e
    control-plane/lifecycle/scale/perp-delivery adapters, #69f public `API-GRD-*` cases and docs
    sync.

- **2026-12-29 — #68a public REST functional suite Track A (complete; Track B #68b open).**
  - **Harness and manifest:** added the Rust `tests/api/` functional crate and directory-discovered cases with an OrbStack profile (default `http://127.0.0.1:8080`, fixed user `1000`, unique-user seeding mode), exact-decimal oracle, JSON/JUnit reports and the CI `api-tests` job. The route coverage manifest started at 131 routes and is now 136 routes after the Grid routes (125 implemented / 5 planned `/api/v1/grids*` / 6 excluded / 0 unowned).
  - **Phases 0–3:** delivered 46 cases spanning foundation/contract (`API-CON-01`–`07`), smoke (`API-SMOKE-01`), spot (`API-SPT-01`–`11`), perpetual (`API-PER-01`–`08`), delivery (`API-DLV-01`–`07`), options (`API-OPT-01`–`08`) and cross-product isolation/recovery/conservation checks (`API-X-01`–`04`), including cancel/amend/batch/mass-cancel, position lifecycles, transfers, funding, mark gates, liquidation, delivery expiry/settlement/bridge, options chain/lifecycle/margin/close-only/batch/listen-key REST.
  - **Assurance boundary and gaps:** Track A is public-REST assurance only, not consensus certification; lifecycle fixture gaps are explicitly pinned in `tests/api/manifests/routes.json` (43 known gaps) and Track B semantic/recovery assurance remains open as #68b. Detailed plan: [`docs/API_FUNCTIONAL_TEST_PLAN.md`](./API_FUNCTIONAL_TEST_PLAN.md).

- **2026-12-28 — #64o simulator account isolation and clean demo user (complete; #64 closed).**
  - **External `liquidity-rs`:** spot/perp/delivery makers now default to dedicated account `9001`,
    the trade simulator to `9002`, and the options maker to `9003` (code defaults, `.env.example`,
    `scripts/supervise-bots.sh`, README). `trade_sim` preserves top-level `clientOrderId` on open
    orders and stale-order recovery only cancels `trade-sim-` client ids on its configured account,
    never manual orders; unit coverage verifies manual/foreign/untagged orders are skipped.
    External gate passed: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`,
    `cargo test` (111 passed); changes left uncommitted in the sibling repository.
  - **Quickstart/seeding/docs:** `quick-seed` now seeds users `0-9` on the 0-999 spot shard and the
    dedicated bot accounts `9001-9003` on `quick-spot-ledger-1` (the 1000+ shard); users `1-4`
    remain reserved for manual traders and user `1` is documented as the clean terminal demo
    default in README, RUNBOOK and quickstart output. Closed #64o and parent #64; active queue
    0 P0 / 6 P1 / 12 P2 / 17 P3. Checks: `k8s_control_plane` fmt, clippy, full `--locked` suite
    (472 + 9 + backup 5+5 + quickstart 16 passed), Rust 1.95.0 check; `kubectl kustomize` for
    deploy/quickstart/lab/production; rendered quick-seed shell syntax; docs/pins checks; regenerated
    `../docs/{rust,api}`.

- **2026-12-28 — #64n spot/perp trade-history chronological ordering (complete).**
  - **BFF:** `/api/v3/myTrades` and `/fapi/v1/userTrades` now sort newest-first by `(time,
    tradeId, orderId)` rather than trade id, so concurrent intents whose intake timestamps land
    out of log order render chronologically. New `X-Next-Cursor` values are opaque
    `time:tradeId:orderId` keys matching that order; legacy numeric and `tradeId:orderId`
    cursors remain accepted, and `fromId` stays numeric. Perp realized PnL still replays fills
    in engine-log order before sorting.
  - **Terminal:** `parseTradeRows` applies the same time-descending tie-break locally so loaded
    history pages render newest-first as received.
  - **Tests:** unit coverage for mixed-timestamp sorting and cursor parsing/legacy semantics, an
    integration test that submits direct ledger intents with out-of-order timestamps and walks
    the time cursor, and terminal `deskHistory` mixed-timestamp coverage.
  - **Docs:** updated `docs/API_REFERENCE.md`, `trading_terminal/README.md` and `TODO.md`
    (closed #64n; #64o follows).
  - **Checks:** `order_system` fmt, clippy `--all-targets -- -D warnings`, `cargo test --locked`
    (214 passed, 2 ignored + drain), Rust 1.95.0 `cargo check --all-targets --locked`; terminal
    `npm run check`, `npm test`, `npm run build`.

- **2026-12-28 — Terminal state API retired; user-scoped WebSocket snapshot and scoped reads.**
  - **Root cause:** `useDesk` scheduled a debounced/max-wait `fresh=1` `/api/v1/state` read for
    every private order-report state change, and the heavy combined state view exposed
    node/engine/ledger/topology/book internals to the browser.
  - **BFF:** removed the public `/api/v1/state` route (the legacy `/demo/api/state` stays
    internal to the embedded demo console and is no longer proxied by the terminal edge).
    `/api/v1/backends` is now a sanitized public projection with engine/ledger addresses,
    internal target ids and routing modes removed. Added user-scoped
    `/api/v1/perp/account` (perp/delivery account, positions, mark/risk, conditionals,
    transfers, `seq`) and `/fapi/v1/openOrders`; both desktop openOrders routes now read only
    the owner-indexed order pages, attach additive `desk` freeze/leverage/parked metadata and
    `X-Desk-State-Version`, and no longer fan out through `app.state`. The desk private-stream
    `SNAPSHOT` now carries assets, own open orders/stops and the perp/delivery account block
    with a conservative event cursor. ExchangeInfo and `/delivery/v1/contracts` publish the
    public symbol-config metadata the terminal needs for client-side estimates; internal
    perp/options/delivery ledger target ids are no longer published in those public discovery
    documents.
  - **Terminal:** initial/reconnect desk state comes from the WebSocket `SNAPSHOT`; normalized
    `executionReport`/`ORDER_TRADE_UPDATE`/`ACCOUNT_UPDATE` frames patch locally with no
    follow-up REST read. Only explicit writes/errors, a bounded reconciliation and a one-shot
    disconnected fallback use scoped openOrders/perp-account reads (with delayed asset fallback
    on the private feed). Delivery discovery uses `/delivery/v1/contracts`; the SPA never calls
    `/api/v1/state`, `/api/v1/backends` or `/demo/api/*`. Added `deskSnapshot` pure helpers and
    transport/source regression tests.
  - **Rollout/verification:** rolled `matchengine-order-system:0.0.41-statefree4` and
    `matchengine-trading-terminal:0.0.41-statefree5` through the manager public upgrade APIs
    (`quick-orders`, `quick-terminal` both `Ready`). Live spot/perp/delivery/wallet checks show
    zero `/api/v1/state` or `/api/v1/backends` calls, WS `SNAPSHOT` rows/freezes/risk, and one
    scoped write reconciliation on ticket submit; order-system tests 213 passed/2 ignored, plus
    terminal `check`/`test`/`build`, docs and pins checks.

- **2026-12-27 — #67f–#67i finish: async-WAL overlap, core workers, front-door keepalive and poll-coalesced read caches (partial on latency gates).**
  - **Engine async WAL + core workers:** `log_store.rs` now writes page-cache WAL appends inline
    on the async-WAL/no-fsync paths (fsync stays on the blocking worker), writes the un-fsynced
    `save_committed` marker inline without rotating segments (the next append checks rotation),
    and `tune_raft_config` sets OpenRaft `broadcast_submitted_on_append = true` for async WAL so
    leader fsync overlaps follower replication/fsync while commit still waits for a quorum of
    durable logs. `StorageConfig`/`cluster_e2e` accept `RAFT_WAL_FSYNC_MS` and
    `MATCHENGINE_ASYNC_WAL`; the image builds `async-wal`.
  - **Control plane:** `RaftSettings` gains `asyncWal` (validated to require `walFsync.mode:
    every`) and `coreWorkers` (validated ≤16); the renderer emits `MATCHENGINE_ASYNC_WAL=1` and
    `RAFT_CORE_WORKERS`. Quickstart shards (`platform.yaml`/`delivery.yaml`) set `asyncWal: true`
    and `coreWorkers: 2`; `OptionLedgerService.status.templateShard` persists the retired
    `quick-options-261225` template snapshot with the same settings so future clones keep them.
  - **BFF caches and front door:** `order_system` uses 10 ms poll-coalescing TTLs for compact/
    full state and `/api/v1/backends`, a shared cached resolved backends state for
    `/api/v1/backends` and full `/api/v1/state`, a 5 ms single-flight per-ledger options
    sequence probe used by read/backends/options caches, and a 100 ms coalesced
    `/options/v1/chain` cache with ETag/304 handling; local writes clear the relevant caches.
    `scripts/quickstart-orbstack.sh` and `scripts/ingress-frontdoor.sh` nginx configs now keep
    HTTP/1.1 keep-alive to the ingress controller instead of sending `Connection: close` per
    request.
  - **Live OrbStack deployment (`match-quickstart`):** rolled control plane
    `matchengine-k8s-control-plane:0.0.41-67finish2`, order BFF
    `matchengine-order-system:0.0.41-67finish3` (manager order-system upgrade API) and engine
    `matchengine-raft:0.0.41-67finish1` to `quick-spot`, `quick-perp`, `quick-delivery`,
    `quick-options-270212` by updating the shard specs (`image`, `raft.asyncWal`,
    `raft.coreWorkers`) and letting the operator roll them serially (all 12 pods Ready with
    `RAFT_WAL_FSYNC_MS=0`, `MATCHENGINE_ASYNC_WAL=1`, `RAFT_CORE_WORKERS=2`; manager
    `/api/v1/ready` clean). Retired
    `quick-options-261225` stays absent from shard/deployment catalog; the active `QQQ-270212`
    chain is 14/14 `TRADING`; options collateral/probe user 3 was funded via the wallet bridge
    (100,000 USDT perp, 10 BTC delivery, ~3.0M USD options) and `liquidity-rs` bots/supervisor
    were stopped before measurements.
  - **Measured evidence (canonical tables in `docs/PERFORMANCE.md`):** canonical `bench_mm_latency`
    (user 3, HPA 1 replica, 14:26Z): sequential p50 0.47–1.06 ms (state spot/perp/delivery/options
    0.50/0.51/0.50/0.49, book 0.71, events 0.55, backends 0.54, chain 0.51, mark 0.47; overview
    1.06; p99 ≤3.5 except backends 10.17 host stall); raw `http.client` ingress sequential p50
    0.23–0.82 ms (fresh state 1.15; p99 ≤4.67 except fresh 17.60 outlier) and 16-worker state
    spot 11,114 rps 1.17/2.10/3.42 ms, perp 10,424 rps 1.31/2.21/3.17, events spot 7,841 rps
    1.70/2.84/4.30 (health floor 1.04/1.84). Canonical `httpx` 16-worker state 4.43/7.37 (spot),
    5.46/9.23 (perp), events 4.80/8.21, but its concurrent `/health` floor is 4.69/8.05 ms
    (Python client-bound). Waited single place bounds 9.45/9.02/4.63/5.04 ms p50 (spot/perp
    include 5 ms REST polling; delivery/options ticket waits); dedicated 20-cycle
    place/amend/cancel p50 4.46–5.96 ms; batches 6.45/8.98 delivery/options server-wait p50;
    `bff_outbox_wait` 4.19/7.34/10.49 p50/p90/p99. Engine leaders now report
    `raft_client_write` p50 2.88 ms/p99 6.3–11.5 ms and `wal_fsync` p50 1.18–1.44/p99 3.7–6.8 ms
    (from pre-finish p50 4.72/p90 27.26). Options dedicated run: 20 warm accept 1.18/1.34 p50/p99
    (80 warm 1.45/5.19), cold 4.36/14.92, waited place/amend/cancel 4.94/5.20/5.02 p50, batch
    place wait 7.19/16.00, native batch cancel 6.95/9.14 p50/p99 vs old sequential 30.39/44.96.
    Local `e2e` 5k offered/s with `RAFT_CORE_WORKERS=2`: service p50 1.22/p99 4.43 ms (from
    8.47); four-node no-fsync preconnected 256/512/1024 in-flight p99 3.80/13.87/6.97 ms;
    four-node every-append async WAL sequential p50 12.08/p99 18.28 ms (79 writes/s; leader
    `wal_fsync` p50 3.93/p99 12.58). Private-WS refresh (HPA 2 replicas): zero missing WS events;
    place WS p50 5.76/5.12/7.61/1.52 ms spot/perp/delivery/options (one 429 ms spot host stall in
    combined run; spot-only repeat 30/30 client IDs and 7.17/12.89 p50/p99; spot combined run
    29/30 IDs, others 30/30).
  - **Status:** #67f, #67g, #67h, #67i remain **partial**. Met: 16-worker event polling, raw
    ingress state/event targets, options accept p50 and 20-sample p99. Not met: strict canonical
    `httpx` state concurrency, waited order p50 ≤2/p99 ≤5 (every-append fsync + serial ledger
    steps), options 80-sample accept p99 5.19 ms, batch-cancel p50 6.95 ms (>5), 5k service p99
    4.43 ms (>1), sustained peak-admitted p99 at 512/1024 in flight, four-voter durable p99
    18.28 ms (>2). No gate was marked met on a host/durability exception; closing the remaining
    gaps needs Linux/NVMe or a separate pinned load generator plus further write-tail work
    (#67b/#67e/#67k).
  - **Docs/checks:** canonical tables/provenance/gates in `docs/PERFORMANCE.md`; updated
    `README.md`, `README_CN.md`, `order_system/README.md`, `TODO.md`, `docs/STORAGE.md`,
    `match_engine/README.md`, `match_engine/README_CN.md`, `docs/KUBERNETES_CONTROL_PLANE.md`,
    `k8s_control_plane/README.md`, `docs/RUNBOOK.md` and public performance pages.
  - **Checks:** `match_engine` fmt, clippy `--all-targets --locked -- -D warnings` (default and
    `--features async-wal`), full `cargo test --locked` (255 lib + 5 + 8 + 117 cluster; 0 failed)
    and `--features async-wal --test cluster async_wal` (3 passed); `order_system` fmt, clippy and
    `cargo test --locked --bin matchengine-raft-demo` (213 passed, 2 ignored); `k8s_control_plane`
    fmt, clippy and full `cargo test --locked` (472 lib + 9 bin + 5 + 5 + 16 passed);
    `kubectl kustomize` for `deploy`, `deploy/quickstart` and `overlays/lab`; Rust 1.95.0
    `cargo check --all-targets --locked` for `match_engine` and `k8s_control_plane`;
    `scripts/check-docs.py`, `scripts/check-pins.py`, `git diff --check`.

- **2026-12-27 — Expired options chain resource cleanup after settlement (completed).**
  - **Operator retirement:** options retirement now discovers unlabeled manifest-owned chains from
    catalog `OptionSeries`/`OptionExpiry` ownership (not only `matching.io/options-chain[-date]`
    labels). A date is eligible when every ledger contract is `Delisted`, terminally `Settled` past
    `settlementTs + settlementDelayMs + delistAfterMs` (the ledger sets `Settled` only after no
    open orders remain and every position is settled; retained settlement history is untouched),
    or archived after calendar `Delisted`, and `settlementTs + settlementDelayMs +
    keepExpiredDays` has elapsed. Unbound manifest-owned series resolve provisional engine
    `symbolId` values through the ledger summary's `symbol_id -> contract_id/target` mapping, so
    chains whose engine symbol ids differ from ledger contract ids still drain and retire.
  - **Template cleanup:** the operator now snapshots the per-expiry clone template into
    `OptionLedgerService.status.templateShard` (live `SymbolShard` wins while present) and deletes
    an empty template shard only after the snapshot is persisted and no deployment references it;
    `options_chain::materialize` and the manager `/plan` endpoint resolve the live shard first and
    the status snapshot otherwise, so future `<target>-<YYMMDD>` clones survive template deletion.
  - **Live OrbStack cleanup:** built/rolled `matchengine-k8s-control-plane:0.0.41-expiryclean3`
    onto `quickstart-manager`/`quickstart-operator`, then rolled `0.0.41-expiryclean4` with template
    snapshot/deletion. The operator removed the 20 static `qqq-261225` ledger bindings/targets,
    pruned its 20 MDRs, Services and StatefulSet, deleted the static `OptionExpiry`/20
    `OptionSeries`/20 `TradingSymbol`/20 `SymbolDeployment`/20 `SymbolRoute` CRs, recorded `261225`
    in `listing.retiredDates`, persisted the template snapshot, then deleted
    `SymbolShard/quick-options-261225` and its remaining shard ConfigMap/PDB/NetworkPolicy (its
    PVCs are marked orphaned for the 7-day retention); the engine catalog/panel now has 4 shards.
    The active `qqq-270212` chain stayed 14/14 `Trading`/ready on its own shard; options ledger
    still retains 382 contract records, 368 settlements and 0 pending outbox; manager
    `/api/v1/ready` clean.
  - **Checks:** `k8s_control_plane` fmt, clippy `--all-targets --locked -- -D warnings`, full
    `--locked` suite (470 lib + 9 bin + 5+5 backup + 16 quickstart); `scripts/check-docs.py`,
    `scripts/check-pins.py`, `git diff --check`.

- **2026-12-27 — #67j canonical HFT baseline, readiness gates and documentation consistency (completed).**
  - **Canonical live baseline:** re-ran the live venue matrix on `match-quickstart` with
    `trade_sim` paused (2026-12-27T07:04:53Z UTC mm run; 07:05:05Z private WS run) on source
    `f1e2ade12cfc72b15fcc8e91242d9f018931f19a` plus the 2026-12-27 working tree, order BFF/engine
    `0.0.41-67i1`, spot/perp/delivery ledgers `0.0.41-wait1`, options ledger `0.0.41-wait2`.
    Harness ran in separate client processes with a persistent `httpx.Client` (64 keep-alive
    connections) and one persistent private WebSocket per product:
    `liquidity-rs/scripts/bench_mm_latency.py` (80 read samples/endpoint, 20 single cycles/product,
    12 × 10-order batches, events `limit=100`, native options cancel batch with `wait_ms=2000`) and
    `bench_private_ws_latency.py` (30 cycles/product, 1 ms REST poll, 5 account samples). Both
    runs cleaned up to zero leftover open orders; the private-WS run lost zero events and preserved
    30/30 client order IDs per product.
  - **Canonical results:** state p50 spot/spot-fresh/perp/delivery/options 0.85/1.44/1.19/0.87/0.90 ms
    (p99 1.55/2.94/12.15/5.01/4.65); book/backends/option mark/events spot 0.97/1.05/0.69/1.12 ms
    p50; 16-worker state spot 1,706 rps at 5.76/11.91 ms p50/p90, perp 996 rps at 7.62/53.39 ms,
    events spot 1,498 rps at 5.47/31.74 ms; waited places spot/perp/delivery/options
    10.52/9.75/5.49/5.17 ms p50 (spot/perp bound includes 5 ms REST polling; delivery/options include
    ticket waits), amend/cancel 5.41–6.50 ms p50 for spot/perp/delivery and 1.49/1.43 ms for options;
    delivery/options 10-order server-wait bounds 7.30/9.75 ms p50, native options batch cancel
    9.30/11.68 ms p50/p99; `bff_ledger`/`bff_outbox_wait`/`bff_total` p50 0.36/4.72/0.92 ms
    (p99 1.57/6.82/7.34 ms). Private-WS place WS p50 spot/perp/delivery/options
    9.50/6.97/8.13/1.63 ms; options WS amend/cancel 0.25/0.28 ms vs REST 1.68/1.81 ms.
  - **Published gates:** added the explicit HFT readiness gate table in `docs/PERFORMANCE.md`
    (sequential reads partial, 16-worker state/events not met, waited/single/batch not met except
    options amend/cancel, #67g steady accept historical met while waited/batch cancel not met,
    #67i 5k/s/admission not met, #67k durable not met, #67l partial, #67m unmeasured). Marked the
    old 2026-12-26/27 live-order block historical, including the pre-fix #67a 14.10/32.82 ms
    fixed-poll fixture and the 2026-11-10 `ee07ba0` book matrix snapshot.
  - **Current-HEAD book re-pin:** 3 fresh `book_replay --matrix` runs on current HEAD gave static
    worst-case 3.296–3.575 M ops/s (median 3.382; CV 1.9–8.9%), normal 5.22–5.79, wide-swing
    5.78–6.04, flash-crash 5.93–6.72 M ops/s; standard `book_replay` deep sweep 8.94M fills/s,
    deep cancel 14.87M/s, BBO advance/query 15.10M/s / 387.3M/s, and `replay_mix` 3.08M ops/s.
  - **Docs/site:** updated `README.md`, `README_CN.md`, `order_system/README.md`,
    `docs/PERFORMANCE.md` (single canonical provenance/table set + historical banners + current
    book re-pin), `docs/zh-CN/PERFORMANCE.md` notice, and the public home/architecture pages
    (`../docs/index.html`, `../docs/architecture.html`) so every live/headline metric, image/source
    provenance, date and caveat match the canonical run. `scripts/check-docs.py` and
    `scripts/check-pins.py` pass; #67j removed from the active TODO queue.
- **2026-12-27 — #67i write-tail profiling, BFF gRPC transport runtime and weighted write admission (partial: 5k p99/sustained targets blocked by OpenRaft/host tail).**
  - **BFF transport path:** added `order_system/src/grpc_runtime.rs` (process-wide multi-thread
    `order-grpc` runtime, `ORDER_SYSTEM_GRPC_WORKERS` default clamped 2–4) and build all engine
    and ledger gRPC channels on it so Actix worker threads do not pin a shared tonic channel
    driver to one worker runtime; replaced the async client-cache lock with a short sync mutex
    and moved the first-attempt postcard payload instead of cloning. Local engine writes clear
    only the affected target's serialized full-state entries; transient state/event JSON cache
    maps clear at bounded entry counts (fixing unbounded cursor/user growth).
  - **Engine admission:** added weighted in-flight order budget
    (`--max-inflight-write-orders` / `MATCHENGINE_MAX_INFLIGHT_WRITE_ORDERS`, default 8,192,
    `0` disables; `--max-inflight-writes 0` disables both). Single writes cost one request slot
    and one order unit; batches cost one slot plus one order unit per request, bounding a
    1,024-request 128-order-batch storm to 8,192 queued orders instead of 131,072 while keeping
    the measured 100×32 batch shape and single-write sweeps admitted. `/admission/status` adds
    `order_limit`, `in_flight_orders`, `peak_orders`; HTTP `/write` with a `Batch` envelope,
    `/write_batch` and gRPC `Write` charge the same weight. Added `match_supervisor` passthrough.
  - **Tests:** admission unit tests for weighted reject/release and zero-limit disable; cluster
    `order_budget_rejects_oversized_batches_and_reports_units` checks 429/200 behavior, status
    fields and applied order count; order-system suite passes with the new cache invalidation
    and grpc runtime paths.
  - **Profile (host-loaded OrbStack; numbers noisy):** current-source 5k offered/s single-node
    no-fsync HTTP service p50 1.20/p90 2.73/p99 8.47 ms, `raft_client_write` p50 720.9 µs/p99
    7.34 ms, `http_edge` 0.64 µs, `http_egress` 2.56 µs, `wal_append` p50 65.5 µs, `sm_apply`
    0.64 µs. BFF inline spot A/B (4 alternating 5s runs, 64 clients, 5k/s, 200 burst): service
    median p50 2.46→2.41 ms, p90 4.73→4.08 ms, p99 15.98→8.16 ms (host-stall range old 5.7–75.9
    vs new 6.8–14.9); `bff_total - bff_engine_write` p50 gap 0.46→0.39 ms; engine `grpc_total`
    p50 unchanged at 0.72 ms. The 5k p99 ≤1 ms and sustained peak-admitted p99 ≤5 ms targets
    remain unmet: OpenRaft proposal/commit wait and host scheduling dominate; sequential
    128-order batches remain sub-ms historically (cluster p50/p99 563/622 µs). **Rollout:**
    `matchengine-order-system:0.0.41-67i1` deployed through the manager upgrade API
    (`quick-orders`, pods Ready) and all five engine shards (`quick-spot`, `quick-perp`,
    `quick-delivery`, `quick-options-261225`, `quick-options-270212`) upgraded through the
    manager shard upgrade API to `matchengine-raft:0.0.41-67i1` with the same release
    (wire v7/snapshot v11), each shard `readyReplicas=updatedReplicas=3` and manager
    `/api/v1/ready` clean. #67i partial.
- **2026-12-27 — #67h read/event concurrency and paging-tail latency (partial: ingress/client tail and options sequence probe remain).**
  - **Response caches:** serialized compact `/api/v1/state` (`include_backends=false`) and full
    `/api/v1/state` (`include_backends=true`) bodies share 5 ms poll-coalescing caches behind
    per-query async slots; `wait_ms=0` `/api/v1/events` pages share a 10 ms serialized cache per
    `(after, limit)`; `fresh=1` and long-polls bypass, local writes clear backend JSON caches and
    `DemoApp` read caches, and catalog reloads clear the backends cache. The state JSON caches
    keep the existing 1 s snapshot cache and engine event-cursor validation underneath.
    `/api/v1/backends` caches its serialized catalog with a 5 ms coalescing window and
    revalidates against options/delivery applied sequences, target phases and catalog revision.
  - **Options reads/serialization:** `/options/v1/overview` and `/options/v1/orders` cache
    serialized bodies validated every request against the options ledger applied sequence and
    catalog revision, invalidated on BFF options writes; order rows use borrowed typed
    serializers and one contracts read per ledger instead of per-row `serde_json::Value` trees;
    overview uses a typed response wrapper.
  - **State/event assembly and paging:** `fetch_state` reads the full book once and parallelizes
    depth/sequence/spread/last-trade/node-status/market-data reads; `state_with_fresh` runs
    state, perp view, target metadata and backends concurrently; `/api/v1/events` default page
    limit is now 100 (max 1,000) with existing `after_log_index`/`after_ordinal` incremental
    cursor paging (smaller pages replace ~160 KB 500-row defaults).
  - **Tests/docs:** order-system suite passes (213 passed/2 ignored + drain; new close-only
    overview cache-invalidation assertion); added `state_full_json_cache`, backends catalog
    cache, events default-limit and cache-invalidation semantics documented in
    `order_system/README.md` and `docs/API_REFERENCE.md`.
  - **Live rollout (`0.0.41-67h7`, order BFF only; 3 pods Ready, `/api/v1/ready` clean):**
    direct one-pod sequential p50 0.60–1.54 ms for state spot/perp/options, book, events,
    assets, backends, demo state and options overview; state delivery 1.35 ms, options chain
    1.24–1.29 ms, options orders 1.44–2.56 ms; p99 mostly 1.6–6.4 ms with host-scheduling
    outliers. Raw 16-worker `http.client` direct pod: state spot 2.26/3.77 and perp 2.15/3.55
    p50/p90, events spot 2.89/5.37 and perp 2.85/4.60 (health floor 2.43/5.38 under host load);
    canonical httpx/ingress 16-worker: state 7.44/43.15, events 28.47/94.70 p50/p90 (ingress
    health floor ~2.3/5.5), so core target is met on the direct server path for events and
    near-met for state but not through the observed ingress/client path; options reads remain
    above 1 ms p50 due to the per-request ledger `stats` sequence probe. Remaining work: ingress
    upstream keepalive/pooling and sequence-probe cache invalidation; #67h stays partial.
- **2026-12-27 — #67g options order-path cleanup and server-side batch cancel (partial: waited/batch targets blocked by engine write floor).**
  - **Batch cancel route:** added `POST /options/v1/orders/cancel/batch` accepting `{user_id,
    wait_ms?, symbol?, target?, orders:[{order_id, symbol?, target?}]}` for 1–128 unique ids.
    It groups orders across contracts by options ledger, does one batch `GetOrders` read and one
    `SubmitBatch` of `CancelOptionIntent` commands per ledger, rejects unknown/foreign/
    symbol-mismatched rows item-locally, treats terminal rows idempotently, and with `wait_ms`
    waits on one `WaitOrders` cancel predicate per ledger until terminal or cancel-dead (legacy
    coalesced-polling fallback on `Unimplemented`). It returns per-item `BatchOrderResult` rows
    in request order (`schema_version:3`, `product:"options"`, common `target` or empty when
    mixed) and never checks trading/close-only gates so cancels remain allowed in close-only.
    The existing dispatcher already batches engine cancels per target; no wire/snapshot change.
  - **Options place path:** a fresh `wait_ms=0` durable placement returns `202` straight from
    `PlaceOptionIntent` without the follow-up zero-wait `WaitOrders` probe (idempotent non-pending
    retries still read the bound/terminal view); the entry path no longer performs a synchronous
    target close-only read and relies on the ledger reserve's contract/status/terms/target gates
    before any hold (the 250 ms trading contract cache stays; margin quotes still check target
    close-only fresh; non-trading contract statuses still refresh immediately).
  - **Tests/docs:** extended `options_bff_native_and_binance_surfaces_round_trip` (terminal
    wait, close-only cancel, per-item unknown/foreign/mismatch, idempotent repeat, duplicate 400)
    and `options_mass_cancel_is_scoped_and_paginates_past_128` (cross-contract request ordering,
    common/mixed target, pending `wait_ms=0`, wrong user, empty batch); documented the route in
    `docs/API_REFERENCE.md`, `order_system/README.md`, `docs/options/OPTIONS_BINANCE_API.md` and
    `docs/ENGINE_WRITE_OWNERSHIP.md`. Updated `/Users/raymond/src/liquidity-rs/scripts/bench_mm_latency.py`
    to replace the options batch-cancel ten sequential DELETE + polling flow with the new route.
  - **Live rollout (`0.0.41-opt67g4`, order BFF only; all pods Ready, `/api/v1/ready` clean):**
    with `trade_sim` paused, steady 80-sample HTTP accept (`wait_ms=0`) p50 1.419 / p99 3.775 ms
    (meets ≤2 / ≤5; a >350 ms idle gap remains 3.4 / 5.5 ms from the contract read plus host
    wake). Waited place/amend/cancel p50 5.83/6.25/6.33 ms (p99 13.3/7.5/10.8), 10-order options
    batch place wait p50 9.28/p99 13.64 ms. New batch cancel over the benchmark's 10 orders
    across 5 contracts: p50 9.29 / p99 14.57 ms (earlier run 8.02/10.11) vs the old sequential
    DELETE + terminal-poll flow 32.72 / 65.18 ms (baseline 33.01 / 43.92) — ~3.5× faster, still
    short of p50 ≤5 / p99 ≤10. The options engine leader reports `raft_client_write` p50 3.67 /
    p90 12.58 ms and `wal_fsync` p50 1.44 / p90 5.24 ms under `RAFT_WAL_FSYNC_MS=0`, and options
    ledger claim/bind/terminal batches add serial steps; the remaining gap needs #67i / an
    approved durability-profile change, so #67g is partial.
- **2026-12-27 — #67f event-driven order waits and wait-path hop removal (partial: latency target blocked by engine write floor).**
  - **Additive ledger watches:** all four ledgers expose a versioned `WaitOrders` RPC
    (`WaitOrder { order_id, kind: Submit|Cancel|Amend, wait_ms }`, max 256 items, per-item wait
    capped at 5 s) that blocks on the applied-sequence watch, enforces the caller's `min_seq`
    read-your-writes barrier, evaluates per-order submit/cancel/amend predicates matching the
    previous BFF polling predicates, returns one coherent `Option<OrderView>` per item, redirects
    to the leader when behind, and exports `*_wait_orders_*` metrics. Wire/snapshot versions are
    unchanged; older ledgers return `Unimplemented`. BFF single and batch waits on
    spot/perp/delivery/options now use `WaitOrders` with deterministic `min_seq`, falling back to
    the retained adaptive `GetOrder`/`GetOrders` polling only on `Unimplemented`.
    `ensure_read_seq` in all four ledger APIs wakes on `state_watch` instead of 10 ms sleeps.
  - **Hop removal:** the spot dispatcher consumes the `AwaitPending` preview page directly
    (`run_once_prefetched`) instead of re-reading `PendingOutbox`; spot ledger-only
    cancel/amend/batch-cancel resolve ownership through shard-first ledger sequence lookups and
    skip engine owner/symbol reads; removed the spot `settle_amend` post-wait re-read and the
    options cancel post-write order read; perp/delivery single binds, cancels and amends use
    `WaitOrders` (batched submit waits already coalesced). Options `--targets` ingestor now runs
    one independent long-poll loop per target (`OptionIngestorTasks`), removing the `tick_all`
    serialization that could delay an `Amended` event (and waited amend) by up to a poll
    interval; options waited amend now settles normally.
  - **Tests:** added ledger `wait_orders_wakes_on_completion_and_times_out`,
    `wait_orders_honors_the_min_seq_barrier`, `wait_orders_follows_the_leader_redirect`,
    perp `wait_orders_wakes_on_perp_bind_and_cancel`, options
    `wait_orders_wakes_on_options_bind_and_cancel`, delivery
    `wait_order_view_tracks_submit_cancel_and_amend_predicates`, and order-system
    `wait_millis_rounds_up_and_preserves_zero`; full `ledger --tests`, `perp_ledger`,
    `delivery_ledger`, `options_ledger` and `order_system` test suites pass.
  - **Live rollout (OrbStack `match-quickstart`):** deployed `0.0.41-wait2` order BFF and
    options ledger over the `wait1` ledgers/dispatchers (all Ready, `/api/v1/ready` clean). With
    `trade_sim` paused, 20 single samples and 12×10-order batches (p50/p99 ms): place/amend/cancel
    6.50/8.19, 6.32/7.68, 6.26/7.28 spot; 6.49/8.21, 6.60/12.26, 6.38/12.62 perp; 5.96/9.84,
    6.69/10.66, 6.00/10.59 delivery; 5.66/14.25, 5.61/11.89, 5.60/13.15 options; batches
    8.33/11.81 spot, 6.54/9.01 perp, 6.42/8.06 delivery, 6.45/8.41 options. Controlled 20-cycle
    spot hop delta: `bff_ledger` p50 0.30 ms, `bff_outbox_wait` p50 5.24/p99 7.86 ms (from
    6.82/18.87 baseline), `bff_total` p50 5.77 ms. This cuts waited single/batch p50 by ~1.3–1.6×
    and wait p99 by ~2.4× over the 2026-12-26 baseline, but misses the ≤2 ms p50 / ≤5 ms p99
    target: the engine leader reports `raft_client_write` p50 4.72/p90 27.26 ms under
    `RAFT_WAL_FSYNC_MS=0` (`wal_fsync` p50 1.57 ms), and ledger claim/bind writes add further
    serial Raft steps. Closing the remaining gate needs the #67i write-tail path or a
    durability-profile change, not another BFF polling removal; #67f stays partial.
- **2026-12-27 — OrbStack 8-hour log review: engine snapshot syscall storm, h2 GOAWAYs and readiness/index-feed hardening.**
  - **Window and findings:** reviewed the last 8 h of logs across all 60 `match-quickstart` pods
    plus control-plane/ingress/TDengine (2026-12-26 15:56–23:56 UTC). No `match-quickstart`
    restarts or OOM kills occurred and the node reported no MemoryPressure. The dominant finding
    was periodic engine snapshots taking **11–66 s** (`quick-delivery-0` median 23.8 s / max
    66.3 s, `quick-spot-2` max 48.9 s, `quick-perp` ~11–12 s) while `quick-delivery-0` cgroup
    `cpu.stat` showed 1.46 s `system` CPU vs 0.63 s `user` CPU: postcard serialized the 16–17 MiB
    `&[u8]` snapshot body through an unbuffered `CrcWriter<File>`, turning every byte into a
    `write(2)` syscall (millions of writes per snapshot). Seven `h2::proto::streams::recv` WARNs
    (`remotely-reset pending-accept streams reached limit (20)`) from `quick-options-ledger-0`
    coincided with its periodic 52 MiB / 100k-order snapshots (last `encode_ms=1196`,
    `cow_clone_us=919222` under a 500m CPU limit): more than 20 canceled RPCs became a
    connection-level `ENHANCE_YOUR_CALM` GOAWAY. Readiness events reported HTTP 503 on packed
    engine pods (`quick-delivery-0/2`, `quick-perp-1`, `quick-options-270212-1`, `quick-spot-1`)
    because supervisor `/ready` probed up to four children sequentially with a 500 ms timeout.
    `quick-options-index` logged three transient failures (16:27, 20:05, 22:04) when Yahoo
    returned HTTP 429 while CNBC TLS handshake timed out, leaving the pricer degraded for ~6 s
    until the next poll.
  - **Engine snapshot fix:** `write_snapshot_payload` now wraps the CRC writer in a 64 KiB
    `BufWriter` before streaming the postcard payload, coalescing byte writes into chunk writes
    and CRC updates; the file format, snapshot version, fsync/rename path and memory profile are
    unchanged. Added a regression test proving a 2 MiB payload produces ≤64 writes rather than
    one per byte; live post-roll snapshots dropped to **27–318 ms** (e.g. `quick-perp-1`
    138 ms/27 ms from 11–17 s, `quick-delivery-0` 183–318 ms from 23.8 s median, `quick-spot-1`
    202 ms from 14.5 s).
  - **Ledger gRPC hardening:** all four ledger API servers and the engine gRPC server set
    `http2_max_pending_accept_reset_streams(Some(256))` (h2 default 20), retaining a bounded cap
    while preventing a burst of canceled BFF/console calls during a snapshot or leader change
    from dropping unaffected RPCs on the same HTTP/2 connection.
  - **Supervisor readiness:** packed-child `/ready` probes now run concurrently with a 2 s
    per-child timeout (still inside the 3 s kubelet probe timeout), instead of sequential 500 ms
    probes; child 503s still fail readiness, while one slow child no longer makes a pod flap.
  - **Index feed fallback:** quickstart `feed.py` now queries Nasdaq's `/api/quote/QQQ/info`
    concurrently beside Yahoo and CNBC (preference Yahoo → CNBC → Nasdaq) and returns as soon as
    any source answers; the checked-in ConfigMap and live `quick-options-pricer` pod were
    updated, and `/health` reports `healthy:true` at the live 679.75 QQQ price.
  - **Observed but not code faults:** 13 `perp_ledger::dispatch` `AmendWouldCross` WARNs were
    application-level rejects from live `liquidity-rs` amendments (the bot logged matching
    `OrderModifyRejected` events); two `perp_mark` Gate source-unreachable warnings at 21:52:43
    were a single transient external timeout that recovered on the next tick without quorum loss;
    one `order system: shared rate-limit store degraded` line at 21:49:58 fell back safely to the
    per-replica cap during a host stall; three TDengine `VND ERROR ... type:sync-timer` internal
    log lines did not affect `/adapter_report` (200) or `/md/klines`. Heartbeat-timeout bursts
    (21:49, 21:51, 23:55) coincided with host CPU/IO saturation while the old snapshots ran;
    stale `ingress-nginx` 12–22 day old dead pods and the HPA quick-orders scale-up at 23:54:58
    were outside this window's application faults.
  - **Live rollout:** built and tagged `matchengine-raft`, `matchengine-ledger`,
    `matchengine-perp-ledger`, `matchengine-options-ledger` and `matchengine-delivery-ledger` as
    `0.0.41-snapfix1` (digests `e88035ee13dc…`, `9423d29bec6f…`, `f332e76e1b38…`,
    `56e90dd8afb8…`, `288e61c34c1a…`), then rolled `quick-options-ledger`, the remaining six
    spot/perp/delivery ledger services (voters + workers), all five engine shards
    (`quick-spot`, `quick-perp`, `quick-delivery`, `quick-options-261225`,
    `quick-options-270212`) through the manager public upgrade APIs with operator
    one-pod-at-a-time rollouts. All five shards report `Ready` rollout 100%; manager
    `/api/v1/ready` is `ready=true errors=0`; every `matchengine-raft` pod is on
    `0.0.41-snapfix1` and every operator-managed ledger pod is on its `0.0.41-snapfix1` image
    (static spot/perp routers and the prebuilt pricer binary kept their existing tags; the
    pricer pod was restarted to load the updated index ConfigMap). New engine snapshots measured
    27–318 ms across spot/perp/delivery/options; the first post-restart options-ledger snapshot
    (52,344,728 B, 100,107 orders) completed in 395 ms (`encode_ms=292`, `write_ms=94`,
    `apply_cow_clones=0`) with no `h2::proto` WARNs, down from 6.2 s / 1.2 s encode and
    919 ms COW clone; the restarted `quick-options-pricer` reports `healthy:true`.
    Two spot dispatchers exited once (`connect ledger API`) during the spot-ledger voter roll
    and were restarted Ready by Kubernetes; their running pods are stable on `0.0.41-snapfix1`
    (all remaining pods are Ready; only old NATS/static-router restart counters and the
    pre-existing spot dispatcher connect-at-startup behavior remain).
  - **Checks:** `match_engine` fmt/clippy (`--all-targets --locked -- -D warnings`) and 251 lib
    tests; `ledger` 87, `perp_ledger` 158, `delivery_ledger` 64, `options_ledger` 97 lib tests;
    all four ledger crates fmt/clippy; `k8s_control_plane` quickstart 16/16 tests;
    `scripts/check-docs.py`, `scripts/check-pins.py` and `git diff --check`.

- **2026-12-26 — OrbStack log resilience fixes.**
  - **Triggers observed in the last 5 h:** during the ledger rollout, four `perp-mark`
    pods were killed by liveness (`exit 137`) before their HTTP server bound; perp bridge,
    delivery/options bridge and delivery ingestor children exited (`exit 1`) when the spot or
    product ledger was briefly unavailable; the manager restarted after 1 s liveness timeouts
    on `/api/v1/health` (whose Kubernetes API checks exceeded 1 s under host load).
  - **Mark liveness/readiness:** `perp-mark` now binds its HTTP server before waiting for the
    ledger instrument and reports `/ready` 503 until fresh mark data exists; `/health` is a
    pure process-liveness endpoint returning 200, matching `delivery-mark`.
  - **Worker startup:** bridge spot-ledger adapters use lazy gRPC channels so bridge workers
    log and retry instead of exiting during ledger rolls; `delivery-ingestor` retries contract
    verification and cursor start with bounded backoff until the ledger and engine are ready.
  - **Manager probes:** quickstart and base manager manifests use 5 s readiness/liveness
    timeouts and liveness `failureThreshold: 5` to tolerate control-plane API latency spikes.
  - **Live rollout:** rebuilt perp/delivery/options ledger images as `0.0.41-logfix1` and
    upgraded all five services through the operator API; patched the manager probe deployment
    directly. All 60 pods are Ready; the four new `perp-mark` pods stayed at zero restarts,
    new bridge/ingestor children reported zero exits, and the retry warnings recovered after
    the ledgers returned.
  - **Checks:** ledger, perp_ledger, delivery_ledger and options_ledger format/clippy/tests,
    k8s_control_plane format/clippy plus quickstart tests, Rust 1.95 checks, four kustomize
    renders, `scripts/check-docs.py`, `scripts/check-pins.py`, `git diff --check`, and the
    live rollout log scan.

- **2026-12-26 — Batch order-API latency follow-up.**
  - **Batch waits:** BFF batch placement now coalesces pending intents into one `GetOrders` read
    per shard/attempt and polls at 250 µs→1 ms through the first ~11 ms bind window, then
    2/5/10 ms; spot batch tickets honor per-ticket `wait_ms`.
  - **Dispatchers:** added additive `GetOrders` gRPC RPCs to perp/delivery ledgers (wire/snapshot
    versions unchanged; clients fall back to bounded-concurrency single reads on
    `Unimplemented`). Perp/delivery dispatchers read a claimed page in one `GetOrders` RPC and
    cache immutable instrument/contract→target mappings; the options dispatcher caches
    contract→target mappings instead of re-reading each contract spec every tick.
  - **Live OrbStack deploy (`match-quickstart`):** order BFF
    `matchengine-order-system:0.0.41-batchperf2`; perp ledger/workers
    `matchengine-perp-ledger:0.0.41-batchperf2` (both shards); delivery ledger/workers
    `matchengine-delivery-ledger:0.0.41-batchperf2`; options ledger/workers
    `matchengine-options-ledger:0.0.41-batchperf2` (all operator API upgrades Ready; spot ledger
    unchanged at `0.0.41-spotfast2`). The batch measurements ran on the preceding
    `0.0.41-batchperf1` ledgers; the final reroll keeps a cached page view for repeated order ids
    (e.g. submit + cancel in one claimed page) and does not change the measured paths.
  - **Measured (30×10 batches, `trade_sim`/simulators paused):** 10-order server-wait batch bound
    p50 spot/perp/delivery/options **10.8/10.2/9.5/10.8 ms** (perp server-wait baseline 17.2 ms;
    previous delivery/options rows 12.5/12.9 ms). Single controls stayed ~8.8–10.5 ms place and
    ~1.8–10.5 ms amend/cancel. The async benchmark spot/perp rows were 19.6/18.4 ms p50; polling ten
    already-bound orders with the harness's fresh `httpx` clients costs 18.7 ms p50.
  - **Checks:** order_system, perp_ledger, delivery_ledger and options_ledger fmt/clippy/tests,
    Rust 1.95 `--all-targets --locked` checks, `scripts/check-docs.py`, `scripts/check-pins.py`
    and `git diff --check`.

- **2026-12-26 — HFT order-API latency pass.**
  - **Transport and BFF waits:** TCP_NODELAY on engine/ledger tonic servers and clients; BFF
    ledger waits use adaptive 250 µs→10 ms polling and no fixed post-amend settle sleep; cached
    `/state` cursor validation is coalesced outside the cache lock; uncached perp/delivery state
    reads coalesce by `(user, asset)` with read-your-writes barriers. Cached spot/perp/options
    state, book, events and assets reads stayed sub-2 ms median and no longer stall at ~42–46 ms.
  - **Spot mutations:** dispatcher retry throttle keyed by outbox generation so repeated amends
    on one order no longer wait ~1 s; spot router applies independent ledger cells concurrently,
    skips redundant page-boundary cursor writes, and uses persistent event streams in the
    quickstart lab. Unbound-sequence retries in the spot router are adaptive instead of a fixed
    25 ms sleep, cutting immediate place→amend latency from ~35 ms to ~10 ms.
  - **Perp/delivery/options:** `UnknownSequence` bind-race retries start at 250 µs and double to
    250 ms within grace; perp/delivery/options dispatchers no longer add a second `idle` sleep
    after an `AwaitPending` timeout; the options dispatcher writes independent contract engine
    targets concurrently, commits their binds in one ledger batch, and handles target-file reloads
    between ticks so reload cannot cancel an in-flight dispatch.
  - **Private WebSocket order events:** spot private-stream resolution retries
    `view_by_sequence` across the dispatcher bind/confirm window (~29 ms bounded adaptive wait),
    probes both identities for amended events, and falls back to a fresh full-book owner read;
    unresolved book-only frames leave `clientOrderId`/`intentId` empty instead of fabricating
    `"0"`. Order BFF rolled to `matchengine-order-system:0.0.41-wsrace1`;
    `bench_private_ws_latency.py --products spot,perp,delivery,options --iterations 30`
    reported spot place/amend/cancel missing 0/30 and client-id preservation 30/30
    (perp/delivery/options controls 0 missing).
  - **Live OrbStack deploy (`match-quickstart`):** order BFF rolled from
    `matchengine-order-system:0.0.41-latency2` to `0.0.41-wsrace1`; spot ledger/workers/routers
    `matchengine-ledger:0.0.41-spotfast2`; perp ledger/workers/router
    `matchengine-perp-ledger:0.0.41-fast1`; delivery ledger/workers
    `matchengine-delivery-ledger:0.0.41-fast1`; options ledger/workers
    `matchengine-options-ledger:0.0.41-fast2` (all operator upgrades or static router image rolls;
    all services Ready; probe user 2 left with zero open orders).
  - **Measured (`scripts/bench_mm_latency.py`, `trade_sim` paused, 80 reads / 20 single writes /
    10×10 batches):** single spot/perp/delivery place/amend/cancel medians ~8–15 ms (from
    10–189 ms; baseline tails up to 233 ms); options amend/cancel ~1.6–2.3 ms, place ~9 ms;
    spot batch all-bound p50 ~17–23 ms (from 142 ms), perp ~19–27 ms (from 517 ms), delivery
    ~11–17 ms (from 510 ms), options 5-contract batch p50 ~12–27 ms (from 130 ms) with the prior
    ~500 ms blind-window tail removed; concurrent perp state ~6–16 ms p50 / 545–1,392 rps (from
    325 ms / 48.5 rps). BFF `bff_outbox_wait` median ~5–6 ms (from 41.9 ms), p90 ~10–21 ms (from
    46.1 ms). Results vary with HPA replica count and host load; raw probe outputs stayed outside
    `reports/`.
  - **Checks:** `order_system`, `ledger`, `perp_ledger`, `delivery_ledger` and `options_ledger`
    fmt/clippy (`-D warnings`) plus targeted lib/integration tests (`poll`, `dispatch_batch`,
    ingest/router, options lib 97 tests), Rust 1.95 `--all-targets --locked` checks,
    `scripts/check-docs.py`, `scripts/check-pins.py` and `git diff --check`.

- **2026-12-26 — Batch order API for perpetual, delivery and options.**
  - **Perp/delivery:** `EngineBackend::place_batch` now supports perpetual and delivery targets:
    validates every ticket (same target, max 64, unique `client_order_id`), reserves all intents in
    one ledger `SubmitBatch` per user shard, rejects partial reservations on item failure, and in
    ledger mode waits for dispatcher binds while inline mode submits one engine `Batch` and binds
    every resting sequence with one ledger batch. `cancel_batch` records perp/delivery ledger-mode
    cancels in one `SubmitBatch` per shard (inline perp/delivery keep sequential cancels).
  - **Options:** added native `POST /options/v1/orders/batch` (1–64 tickets, cross-contract;
    grouped per ledger `SubmitBatch`, per-item errors, shared batch outcome envelope) and unified
    `/eapi/v1/batchOrders` POST/DELETE plus native scoped mass-cancel on batched ledger
    `SubmitBatch` commands instead of per-item loops. Batch amend is not exposed; cancel batch +
    place batch is the documented replacement path.
  - **Tests/docs:** perp ledger+inline batch place/cancel and rollback, delivery ledger flow and
    inline engine `Batch` integration, options cross-contract native/EAPI batch and mass-cancel
    regression tests; updated `order_system/README.md`, `docs/API_REFERENCE.md`,
    `docs/options/OPTIONS_BINANCE_API.md`, `docs/ENGINE_WRITE_OWNERSHIP.md`.
  - **Live OrbStack deploy (`match-quickstart`):** built
    `matchengine-order-system:0.0.41-batch1`
    (`sha256:7b1dfe0dc2ae34c01b80cd10737b691810702852d2de3500003c7a6a855d63a7`) with
    `docker/orbstack.Dockerfile --target order_system`, rolled `quick-orders` through the manager
    `POST /api/v1/order-systems/quick-orders/upgrade` API (deployment `2/2` Ready, status `Ready`).
    Live smoke: `/options/v1/orders/batch` returns `400` for an empty ticket list and the per-item
    `batch item 0` rejection envelope for an unknown contract; `/api/v1/orders/batch` on perpetual
    and delivery reaches the new product validation (`batch item 0: perp/delivery ...`) instead of
    the old unsupported error, without creating orders.
  - **Checks:** `order_system` `cargo fmt --check`, `cargo clippy --all-targets --locked -D
    warnings`, full `--locked` tests (205 lib + drain), Rust 1.95 `--all-targets --locked` check,
    `scripts/check-docs.py`, `scripts/check-pins.py`, `git diff --check`.

- **2026-12-25 — Options rotation after `qqq-261225` expiry, zero-mark log quieting, and live Trading successor.**
  - **Log review fixes (three options/market-data warnings):** `options-risk` now treats a
    non-positive replicated mark as a no-op (`usable_risk_mark`) instead of logging
    `replicated mark is not positive` on every tick; `options-pricer` filters expired contracts
    before evaluation and publishes a healthy empty chain when every configured contract has
    expired (keeping the underlying index/feed fresh) instead of logging `invalid_contract`;
    `market_data_system` mark sources accept unhealthy zero mark/index responses and project the
    last positive public mark/index with `healthy=false` instead of rejecting the payload. Added
    unit regressions for all three and rolled options-ledger `0.0.41`
    (`sha256:884acaf990110cee5eb1b96e237ba8f7e307284811864b2f3ab8be77db935159`), the static
    options-pricer image, and market-data `0.0.41`
    (`sha256:3f1ec2ab588328aa258b5f1c2018245d92c252be995c2c662b0b45fcf794aa57`) through the
    manager upgrade APIs; live chain/MDR status returned Ready and no risk/pricer warnings recurred.
  - **Chain rotation:** `OptionListingSession.openTime` may now be empty to omit the pre-open
    gate (`open_ts: 0`), `listingLeadTradingDays` accepts up to 60, per-expiry shard rotation waits
    for the expired generated date to drain/retire before materializing its successor,
    `status.chain` ignores terminal `Settled`/`Delisted` expiries when computing
    `ChainReady`/`ListingPartial`, and optional `placement.shardMemoryRequest` lowers the cloned
    per-date shard's memory request (limits inherited) so aggregate capacity preflight admits it
    beside the historical static shard. The quickstart now enables weekly listing with
    `liveExpiries: 1`, `listingLeadTradingDays: 34`, `openTime: ""`, a 7-strike (14-contract)
    live-index ladder and `shardMemoryRequest: "384Mi"`; `retiredDates` still suppress the
    historical dates through `270205` and the static 20-contract `qqq-261225` chain/CRs remain
    untouched with ledger settlement history.
  - **Live OrbStack deploy (`match-quickstart`):** built `matchengine-k8s-control-plane:0.0.41`
    (`sha256:a4168492d38fcfbc74540d0c116852f1ba73b30437d8626a6a38875eecf2ffd8`), tagged
    `0.0.41-rotate6` and rolled `quickstart-operator`/`quickstart-manager` (the first materialized
    shard hit aggregate capacity preflight; updating the generated shard request to `384Mi` via
    `PUT /api/v1/shards/quick-options-270212` admitted its StatefulSet). Manager status is `Ready`
    with 34 contracts: `qqq-261225` remains 20 `Settled` and the new `qqq-270212` is 14/14 ready
    `Trading` (`openTs: 0`, expiry 2027-02-12 16:00 ET); all six conditions (Available,
    DiscoveryRegistered, DiscoveryReady, ChainReady, ListingPartial false, SettlementPending false)
    are green. BFF `/options/v1/chain` through the terminal front door returns 14
    `TRADING` rows with bid/ask/mark/IV/Greeks and the pricer `/ready` reports `healthy: true`
    with 14 marks. Options-ledger summary: 382 contracts (14 Trading, 368 historical
    settled/delisted), 368 settlements, 0 positions/outbox pending, 368-contract history preserved;
    market-data reports 42 symbols ready; node `MemAvailable` settled around 2.9 GiB with a new
    shard pod using ~46–50 MiB and no OOM events.
  - **Checks:** `k8s_control_plane` fmt, clippy (`--all-targets --locked -D warnings`), full
    `--locked` tests (464 lib + 9 bin + 5 backup_bundle + 5 backup_cronjob + 16 quickstart) and
    Rust 1.95 `--all-targets --locked` check; `options_ledger` and `market_data_system` fmt,
    clippy (`--all-targets --locked -D warnings`), full `--locked` tests and Rust 1.95 checks;
    `scripts/check-docs.py`, `scripts/check-pins.py`, `git diff --check`. Changes committed.

- **2026-12-25 — OrbStack 8-hour log review: retained heap OOMs, delivery pack quota, perp-mark epoch race, legacy backup RBAC.**
  - **Log findings:** `quick-delivery-{0,1,2}` hit their 512 MiB cgroup limit repeatedly (27
    `CONSTRAINT_MEMCG` kills; `memory.events` `oom_kill` 8/11/8) because four packed processes kept
    `maxEvents 32768`; child `SIGKILL` restarts produced Raft heartbeat and market-data
    `reset_snapshot` warnings. A kernel global OOM at uptime 68248s (~00:32:54 UTC) killed
    `perp-ingestor` in `quick-perp-router`, and node `MemAvailable` stayed around 0.4–0.5 GiB with
    `quick-options-{0,1,2}` at ~1.06 GiB each and ledger voters at 385–663 MiB. Periodic
    `perp_mark: mark checkpoint rejected ... StaleMark` warnings came from per-instrument mark
    workers racing the ledger-global `mark_epoch`. Legacy `match-control` backup CronJobs still
    referenced the deleted `matchengine-k8s-control-plane:operator-v104` image, and its
    `match-backup` ClusterRole lacked the newer control-plane CRDs.
  - **Memory fix:** added `matchengine_service::spawn_glibc_heap_trimmer` (`shared/service/src/heap.rs`),
    a 30-second `malloc_trim(0)` thread for Linux/glibc processes, started by the engine binary and
    all four ledger voter binaries before entering Tokio. Built and rolled
    `matchengine-raft@sha256:6f28eb473bca0726ebd7e5b8094b9533926a27707c635552a000d9aff7289ae9`
    (`quick-options-261225`, then `quick-spot`, `quick-perp`, `quick-delivery`) and
    `matchengine-ledger@sha256:3295366a27d40ca4562ba76b028191024a670a5a0f0ff8b4079df49ad8726d77`
    (both spot ledgers), `matchengine-perp-ledger@sha256:04050d7e7df7db7954eedc92c39b712bd08d1b19457d5390cdbf79ca3cba910e`
    (both perp ledgers), `matchengine-options-ledger@sha256:df5183405eefe0df9a3a4b0fc77aaaf1daea5c3d4d3843dec1127b34b59da832`
    and `matchengine-delivery-ledger@sha256:3de335edfe7581a3d03c555108023414fa9c581116befcc7fe26f94938e69ac0`
    through the manager upgrade APIs with operator one-at-a-time rollouts. Post-roll `kubectl top`:
    options pods ~546–560 MiB (from ~1.06 GiB), options-ledger 279 MiB (from 635), perp-ledger
    423 MiB (from 663), spot-ledger 174 MiB (from 385), delivery-btc 430 MiB, quick-delivery
    253–259 MiB (from 431–445), spot/perp engine pods 96–145 MiB; node `MemAvailable` recovered
    to ~3.95 GiB. Lowered checked-in `quick-delivery` `spec.quotas.perProcess.maxEvents` from
    32768 to 4096 (applied live through manager `PUT /api/v1/shards/quick-delivery`; quickstart test
    asserts the cap); delivery pods need both the quota cap and the trimmer to stay well below the
    512 MiB cgroup limit with `oom_kill 0`.
  - **Perp mark fix:** `perp-mark` now stamps a fresh observation epoch before trigger/checkpoint
    submission, advances its local checkpoint epoch, and retries expected `StaleMark` rejections on
    the next mark tick without a warning unless the rejection persists (5 consecutive attempts).
    Rolled the final perp-ledger image above; no `StaleMark` warnings after restart.
  - **Backup fix:** updated the `match-backup` ClusterRole in `k8s_control_plane/deploy/rbac.yaml` to
    cover every `CrdKind::ALL` plural (all 17 CRDs, previously only 9) and added a manifest
    regression test in `tests/backup_cronjob.rs`. Applied the RBAC, patched both live
    `match-control` CronJobs from the missing `operator-v104` image to the local
    `matchengine-k8s-control-plane:0.0.41` image, updated the backup scripts ConfigMap to the
    checked-in version, and additively set `natsUrl`/`optionsListenKeyBucket` on the dormant
    `match-eu-1/orders` OrderSystem so the legacy catalog validates under the current validator.
    Manual backup + verify + restore-drill + hourly status Jobs now pass and publish a fresh signed
    `fx-eu-01` bundle under `match-control/match-backup-status`; temporary verify Jobs were removed.
  - **Checks and live state:** `cargo fmt --check` for all touched crates; `cargo clippy
    --all-targets --locked -- -D warnings` for `shared`, `match_engine`, `ledger`, `perp_ledger`,
    `options_ledger`, `delivery_ledger` and `k8s_control_plane`; Rust 1.95.0 `cargo check
    --all-targets --locked` for `shared`, `match_engine`, `k8s_control_plane` and
    `delivery_ledger`; `shared` workspace tests (44 passed), `perp_ledger` tests (157 unit +
    integration suites), `k8s_control_plane` backup/quickstart tests (20 passed),
    `scripts/check-docs.py`, `scripts/check-pins.py`, `git diff --check`. Live manager
    `/api/v1/ready` is `ready=true errors=0`, `/md/ready` reports history/store ready with 0 dropped
    events/rows, `/md/klines?symbol=btcusd-261225&interval=1h&limit=500` returns 200, options chain
    is 20/20 `trading`, and delivery-btc/delivery-eth each report 2 contracts Ready. Changes remain
    uncommitted.

- **2026-12-24 — `/md/klines` 503 after OrbStack resume: TDengine query memory limit was never applied.**
  - **Root cause:** the lab manifests set `minReservedMemorySize 1024` in the TDengine
    `taos.cfg` ConfigMap but left `forceReadConfig` at its default `0`, which tells TDengine
    3.3.x to use the dnode's persisted mnode local configuration instead of the file.
    `taosd -C` and `show dnode 1 variables` therefore reported `minReservedMemorySize 0`, so
    TDengine auto-reserved 20% of the 12 GiB OrbStack VM (~2.45 GiB). After the OrbStack resume
    brought workloads back, host `MemAvailable` settled around 2.2–2.4 GiB, below that reserve;
    every taosd query was rejected locally with `Query memory exhausted` (`0x8000073A`, SQL
    error `1850`), which market-data reported and `/md/klines` returned
    `503 {"error":"store unavailable"}`. `ALTER DNODE ... 'minReservedMemorySize' '1024'` also
    failed with `1853` while available memory was below TDengine's 5 GiB/4 GiB alter guard.
  - **Fix:** added `forceReadConfig 1` to `k8s_control_plane/deploy/tdengine.yaml` and
    `k8s_control_plane/deploy/quickstart/tdengine.yaml` so the checked-in local settings
    (including `minReservedMemorySize 1024`) override the persisted mnode copy on every start.
    Applied the quickstart manifest and restarted the `tdengine` Deployment. `taosd -C` and
    `show dnode 1 variables` now report `forceReadConfig=1` and `minReservedMemorySize=1024`;
    `/md/klines` returns 200 for `btcusd-261225` (`limit=500`), `ethusd-261225`,
    `btcusd-270326` and `gbpusd`, `/md/ready` reports `history.ready=true`/`store.available=true`
    with 0 dropped events/rows, the TDengine PVC and bar state survived the restart, manager
    readiness reports `ready=true errors=0` and the options chain remains 20/20 `trading`.
    Updated the quickstart manifest test to assert the config-file override; changes remain
    uncommitted.

- **2026-12-24 — Options chain disappeared at UTC midnight; ExpiryHalt positions parked awaiting a 24h-late settlement timestamp.**
  - **Root cause:** the checked-in static `OptionExpiry qqq-261225` in
    `deploy/quickstart/platform.yaml` used midnight-UTC placeholders instead of the configured
    `16:00 America/New_York` session: `lastTradeTs: 1798070400000` (2026-12-24 00:00 UTC),
    `expiryTs: 1798156800000` (2026-12-25 00:00 UTC) and `settlementTs: 1798243200000`
    (2026-12-26 00:00 UTC). At the 23:55 UTC cutoff / midnight last-trade time the options-expiry
    worker set all 20 contracts to `ExpiryHalt` and cancelled/released their working orders; open
    positions in users 2/3 stayed open awaiting `settlementTs` two days later. The terminal filters
    `expiry_halt`/`settling`/`settled` contracts out of the live chain, so no QQQ chain rendered,
    and the replicated contract specs could not be fixed by reloading `contracts.json` (immutable
    terms are not overwritten).
  - **Fix:** corrected the static `OptionExpiry` to the configured session times:
    `expiryTs = lastTradeTs = 1798232400000` (2026-12-25 16:00 EST / 21:00 UTC) and
    `settlementTs = 1798232460000` (21:01 UTC, 60s settlement delay), keeping
    `cutoffMs: 300000` and the USD cash settlement fallback. Appended
    `OptionCommand::RescheduleContract` / `OptionOutcome::ContractRescheduled`,
    `OptionLedgerClient::reschedule_contract` and `options-cli reschedule-contract`; the state
    machine validates timestamp ordering, rejects settled/settling/delisted contracts, and keeps
    existing orders, positions, collateral/holds and settlement history untouched. Added a state
    regression test and quickstart catalog assertions for the static expiry schedule.
  - **Live repair:** patched live `OptionExpiry/qqq-261225`, built and rolled
    `matchengine-options-ledger@sha256:a1f9d7917577ff5b5c493a3d4cd09b82cd4f031a676708bc5e456435f34cc9ec`
    through manager `POST /api/v1/option-ledger-services/quick-options-ledger/upgrade` (operator
    rolled the voter and worker supervisor), then rescheduled contracts 1-20 and set them back to
    `Trading` through `options-cli`. Ledger metrics now report 20 Trading / 0 ExpiryHalt / 348
    previously settled contracts; the reschedule preserved the open positions, collateral/holds and
    settlement history (the remaining positions then closed through normal live orders, leaving
    0 stuck positions). Manager
    `ChainReady=True` with 20/20 ready contracts and `OptionExpiry` status `Trading`; BFF
    `/options/v1/chain` returns all 20 rows with `status:"trading"`, `tradingStatus:"TRADING"`,
    `expiryTs:1798232400000`, `settlementTs:1798232460000`; `/options/v1/mark` is healthy. At the
    corrected 2026-12-25 21:00 UTC expiry, the expiry worker will halt and settle any open
    positions in USD cash via `SettleExpiryBatch` at 21:01 UTC instead of waiting until
    2026-12-26; `/md/klines` remains 200 and `/api/v1/ready` is `ready=true errors=0`.
  - **Checks:** `options_ledger` fmt/clippy/tests (`--locked`, including new reschedule state test),
    `k8s_control_plane` fmt/quickstart 15/15, `order_system` `cargo check --all-targets --locked`,
    Rust 1.95.0 check for `options_ledger`, `scripts/check-docs.py`, `scripts/check-pins.py`,
    `git diff --check`. Changes remain uncommitted.

- **2026-12-24 — OrbStack global OOM cascade and `/md/klines` 503 root cause.**
  - **Root cause:** the 12 GiB OrbStack VM ran with pod swap disabled (`memory.swap.max=0`)
    and global OOM killed low-request Burstable pods every few minutes. Two allocator-retention
    problems plus a TDengine sidecar consumed the headroom:
    (1) ledger voters never set `MALLOC_ARENA_MAX`, so glibc created up to `8 * CPUs` per-thread
    arenas and retained freed 64 MiB arena heaps after snapshot/state rewrites. In the live node
    `quick-options-ledger-0` held 1.08 GiB RSS of which 918 MiB was anonymous arena mappings
    (13 x ~64 MiB); `quick-perp-ledger-0` was 767 MiB, `delivery-btc-0` 806 MiB, `delivery-eth-0`
    489 MiB and `quick-spot-ledger-0` 513 MiB (~3.6 GiB total);
    (2) packed engine supervisors capped children at `MALLOC_ARENA_MAX=2`, but each active
    contract still kept a second 64 MiB arena heap, so the three 20-contract `quick-options` pods
    sat at ~1.1 GiB each; and
    (3) the TDengine `ipv4-bridge` Node sidecar was OOM-killed 88 times (`CrashLoopBackOff`) on a
    128 MiB limit, leaving Service port 6041 without a listener and moving the adapter to 6042;
    market-data `/klines` then returned `503 {"error":"store unavailable"}` after 5 s TDengine
    timeouts/breaker opens, and internal keeper/explorer requests to `localhost:6041` failed on
    IPv6 `::1`.
  - **Ledger fix:** added `matchengine_ledger_kit::runtime::limit_glibc_arenas()` calling glibc
    `mallopt(M_ARENA_MAX, 2)` (overridable by `MALLOC_ARENA_MAX`) before building the Tokio
    runtime in the spot, perp, options and delivery voter binaries. Built and rolled every voter
    through the manager upgrade APIs:
    `matchengine-ledger@sha256:6004853541987b921f425679828b9e441e33cf1ca60626b71a9a246cadc7a14b`
    (`quick-spot-ledger`, `quick-spot-ledger-1`),
    `matchengine-perp-ledger@sha256:d9545e6728964ec873975451e90ae20b06cdc16e267980f5f7316886f0d5e1fb`
    (`quick-perp-ledger`, `quick-perp-ledger-1`),
    `matchengine-delivery-ledger@sha256:162c3bbfd88a5a9ca42f351ffc23151c4b2fa11142e4beb6b40b3667b61386fe`
    (`delivery-btc`, `delivery-eth`) and
    `matchengine-options-ledger@sha256:2a0d94c724a59a26deef68f90fa5fce480579e4f928994f3370edcd1767bc7d8`
    (`quick-options-ledger`), each with operator one-at-a-time rollout. Post-roll `kubectl top`
    memory: options-ledger 1,052 MiB → 281 MiB, perp-ledger 746 MiB → 443 MiB, delivery-btc
    784 MiB → 324 MiB, delivery-eth 473 MiB → 160 MiB, spot-ledger 498 MiB → 177 MiB.
  - **Engine fix:** changed `match_supervisor` children default from `MALLOC_ARENA_MAX=2` to `1`
    (still overridable) so packed contracts share the main arena instead of retaining an extra
    64 MiB arena. Built and rolled
    `matchengine-raft@sha256:bdf1cdaad8140726c57adc60024989631f29218f6c7c90af183923d1456a53e6`
    through manager `POST /api/v1/shards/{name}/upgrade` for `quick-spot`, `quick-perp`,
    `quick-delivery` and `quick-options-261225`; all four report `Ready` with rollout
    `complete=true`, 3/3 updated/ready. Options pods dropped from ~1.1 GiB to ~550-590 MiB.
  - **TDengine fix:** removed the unnecessary `ipv4-bridge` sidecar and `TAOS_ADAPTER_PORT=6042`
    override from `deploy/tdengine.yaml`, `deploy/quickstart/tdengine.yaml` and
    `deploy/tdengine-ha.yaml` (and docs/tests); taosAdapter's dual-stack listener serves REST
    directly on 6041 for IPv4 ClusterIP and localhost IPv6. Applied the quickstart manifest;
    `tdengine-744587687b-p4znd` is `1/1 Running` with no restart/OOM.
  - **Live verification:** node `MemFree` ~3.13 GiB / `MemAvailable` ~3.37 GiB (`kubectl top node`
    7.8 GiB / 64%, zram swap only ~115 MiB used by system, all new pods `swap=0`), no new OOM
    events and no restarts after rollout completion; manager `/api/v1/ready` is `ready=true errors=0`; all
    shards/ledgers/workers Ready; baseline ledger state retained (`quick-spot-ledger-0` applied
    52.07M, perp 7.997M, options 9.192M, delivery 2.631M/0.942M, 28 routes/targets present);
    `/md/klines` returns 200 in ~20-120 ms for `btcusd-261225`, `btcusd-270326`, `ethusd-261225`
    and `gbpusd` at `1m`/`1h` with `limit=500`.
  - **Checks:** `shared`, `ledger`, `perp_ledger`, `options_ledger`, `delivery_ledger` and
    `k8s_control_plane` fmt/`clippy --all-targets -- -D warnings`; `shared` workspace tests,
    `ledger`/`perp_ledger`/`options_ledger`/`delivery_ledger` full `--locked` test suites,
    `match_engine` `match_supervisor` unit tests 8/8 and `k8s_control_plane` quickstart
    integration tests 15/15; Rust 1.95.0 `cargo check --all-targets --locked` for `shared`,
    `delivery_ledger`, `ledger`, `perp_ledger`, `options_ledger`; quickstart/deploy/lab kustomize
    renders; `scripts/check-docs.py`, `scripts/check-pins.py`, `git diff --check`. Changes remain
    uncommitted.

- **2026-12-23 — Terminal order-book side tags fully visible and aligned across views.**
  - **Layout:** `.book-price-button` now uses `space-between` with the `BID`/`ASK` tag left-aligned and the price right-aligned, `.book-side-tag` no longer shrinks or wraps, and the price column was widened to 41% (size/total 29.5% each) with tighter 6px cell padding and 10px headers. The tag is no longer pushed outside the price cell and clipped by `.book-side` overflow in perp/delivery, and spot no longer leaves a large gap before `BID`/`ASK`.
  - **Live:** built and rolled `matchengine-trading-terminal:0.0.41-booktag2`
    (`matchengine-trading-terminal@sha256:844561495bced7f55ec9e446fbaa4104f6a95acdf06637e4d86bc48828d006a7`)
    through manager `POST /api/v1/trading-terminals/quick-terminal/upgrade`; browser verification in spot, perpetual and delivery shows the full `ASK`/`BID` tags at the 6px cell start with right-aligned prices, and options remains intact. `npm run check`, `npm test` and `npm run build` pass; changes remain uncommitted.

- **2026-12-23 — Options chart 1s history bars preserved (quiet-window zero volume).**
  - **Root cause:** `useOptionsMarket.historyRows` validated `/eapi/v1/klines` rows as
    `values[1..4] > 0`, where `values[4]` is volume. Market-data densifies quiet windows with the
    previous close and zero volume, so every quiet 1s (and many 1m) options bar was dropped from
    the chart; a contract with no recent trades rendered "No contract bars yet" despite 500 valid
    bars from the API. The parser also skipped open-price validation.
  - **Fix:** moved kline parsing to `parseOptionKlines` in `trading_terminal/src/lib/optionsMarket.ts`
    and validate only OHLC (`values[0..3]`), allowing zero-volume flat candles; added regression
    tests for zero-volume bars and invalid OHLC rows.
  - **Live:** built and rolled `matchengine-trading-terminal:0.0.41-optionsbars1`
    (`matchengine-trading-terminal@sha256:349638e94bb0e86dee4769e06a1999ab71f55a0ee9751009cc610cd58889b97a`)
    through manager `POST /api/v1/trading-terminals/quick-terminal/upgrade`; browser reload of the
    options chart at contract 15 (`QQQ-261225-670-C`, 1s) now shows `intraday history loaded`
    with continuous 1-second candles/table rows instead of "No contract bars yet".
    `npm run check`, `npm test` and `npm run build` pass; changes remain uncommitted.

- **2026-12-23 — Delivery-futures chain rotation/administrative cleanup drill.**
  - **Ledger/workers (`delivery_ledger/`):** appended `ConfigureContract`/
    `UpdateContractSpec`/`AdminCloseContract` commands and `ContractUpdated`/`AdminClosed`
    outcomes + `InvalidSettlementPrice`. `ConfigureContract` updates mutable
    `contractType`/`displayAlias` while preserving runtime status; `AdminCloseContract`
    atomically expires every non-terminal order (releases holds), cancels pending conditionals,
    settles every open position at the explicit price or a fresh replicated mark (stale/missing
    rejects), releases isolated margin, removes target gates and idempotently tombstones the
    contract `Delisted`; late fills on terminal contracts remain ignored. Bootstrap
    `sync_file` hot-reloads mounted `contracts.json`; `delivery-mark` reloads contract sets by
    content hash (`MarkStore::sync_configs`); `delivery-expiry` consumes
    `adminClose`/`adminClosePrice` (live mark fallback when price is omitted); `delivery-cli`
    gained `admin-close`; state/mark tests cover admin close, idempotency, stale marks and late
    fills.
  - **Control plane (`k8s_control_plane/`):** `DeliveryLedgerService.spec.contracts` carries
    additive `adminClose`/`adminClosePrice` staging plus `spec.retiredContracts` history;
    generated contracts stay bound until the ledger reports `Delisted`. Manager
    `POST /api/v1/delivery-ledger-services/{name}/contracts/{contract}/close` requires typed
    `confirm` and accepts optional `settlementPrice`/`reason`; the operator waits for
    `Delisted`, removes the binding (keeping history), disables generated deployments/routes,
    waits through a 60 s grace while verifying workers/configs/targets/registrations/engine
    children drained, then deletes generated CRs and symbols; `LiveContract` is tombstoned.
    `OrderSystem.spec.deliveryDiscovery` renders dynamic `delivery-targets.json` (static targets
    remain supported) and the BFF hot-reloads it. Engine NetworkPolicy now admits
    `match-delivery-ledger` workers on the gRPC range and the control-plane namespace on
    supervisor `/processes` port `9090`. Delivery ingestor work specs gain
    `startAtOldest` (default true, rendered as `--start-at-oldest`) matching perp, so a new or
    rotated contract never tail-starts past fills dispatched before its first ingestor tick.
    Quickstart OrderSystem delivery targets migrated to `deliveryDiscovery`; render/provision/
    RBAC/reconcile tests updated, `cargo fmt` applied across touched crates.
  - **Live OrbStack drill:** built/loaded `matchengine-k8s-control-plane:0.0.41-deliveryrotate5`
    (digest `sha256:3e6cae2b19f800ee389aaaac0cc1acdba9059c797efd1ac59500a61e73ccb537`) and
    rolled `quickstart-manager`/`quickstart-operator`; the operator re-rendered the engine
    NetworkPolicy with the delivery-worker gRPC and control-plane supervisor `9090` rules and
    updated `delivery-btc` workers config with `--start-at-oldest` without rolling any baseline
    pod. Staged a temporary `btcusd-270115-drill` (symbol/target/contract 9001) onto the existing
    `quick-options-261225` slot 20 through manager `POST /api/v1/bundles` plus
    `PUT /api/v1/delivery-ledger-services/delivery-btc`; no new pods were created (all three
    quick-options pods started the child and workers/targets/MDR/`LiveContract` appeared).
    Bridged 0.02 BTC to users 8/9 and placed crossing/resting orders; user 1's live maker
    generated fills/positions/open orders. First drill blockers found and fixed: quick-options
    NetworkPolicy did not admit delivery workers (dispatcher/ingestor `Unavailable` until added)
    and the operator could not reach supervisor port 9090 to verify engine drain (cleanup stuck
    `delivery_retirements_pending=1` until the rule was added). Also observed new-target ingestor
    tail-start skipping early fills; fixed by `startAtOldest: true`. Called close with
    `confirm=9001`, `settlementPrice=47250.0`, `reason=delivery rotation drill`: expiry worker
    logged `admin_close={9001}`, `open_orders_expired=12`, `positions_settled=2`,
    `settlement_price=Some(47250)`, `done=true`; ledger returned `Delisted` with 2 immutable
    settlement records (price 47250, evidence `admin contract close`), zero pending outbox and
    holds restored to the baseline. Operator removed the contract binding (`retiredContracts`
    retains 9001), dropped BFF target/order target, worker/contracts ConfigMaps, MDR and engine
    child, deleted generated `TradingSymbol`/`SymbolDeployment`/`SymbolRoute`, and kept the
    tombstoned `LiveContract`; users 8/9 accounts unlocked (free 0.02/0.019999..., locked 0), no
    9001 positions remained, baseline `btcusd-261225`/`btcusd-270326` delivery and 20
    `qqq-261225` options targets stayed live, and no baseline engine/ledger/worker pod changed
    UID or restart count. Changes remain uncommitted.
  - **Checks:** `delivery_ledger` fmt/clippy(`--all-targets -D warnings`)/`--locked` tests
    (63 lib + bins/doc); `order_system` fmt/clippy/`--locked` tests (201 + drain, 2 ignored NATS);
    `k8s_control_plane` fmt/clippy/`--locked` full suite (460 lib + 9 bin + 24 integration + 15
    quickstart); `scripts/check-docs.py`, `scripts/check-pins.py`, `git diff --check`.

- **2026-12-23 — Perp/delivery terminal Freeze after private order patches (options audit).**
  - **Root cause:** the same event-driven patch path as spot. Private order frames carry no
    `economics`; `patchDeskStateOrder` dropped changed/new rows' estimates, and perp/delivery had
    no client-side estimator while market-maker churn replaced orders every few hundred ms. The
    BFF snapshot projection already returns economics for resting perp/delivery rows (in the live
    audit, 9/10 perp and 9/9 delivery; one newest perp row can race its ledger bind and stay
    `unestimated` for one snapshot). Options is not shown in that table: its Open Orders table has
    no Freeze column and reads `/options/v1/overview`; generic `/api/v1/state` option orders still
    report `economics: null` / `unestimated` because collateral lives in the options ledger.
  - **Fix:** `trading_terminal/src/lib/deskFreeze.ts` mirrors the ledger's 18-scale fixed math for
    linear perps (leverage, reduce-only, quote-precision margin+fee ceil) and inverse delivery
    futures (multiplier, base 1e-8 margin/fee rounding); derivative metadata (leverage, multiplier,
    fee rate, reduce-only inference) is recovered from the existing row or a sibling. `deskPatch`
    re-prices amended/new perp/delivery rows immediately using the private frame's `R` flag and
    preserved fee/unit fields; `OrdersPanel` also estimates a snapshot row whose economics lagged
    its ledger bind.
  - **Checks/live:** added `deskFreeze` and `deskPatch` regression tests (exact live fixtures);
    `npm run check`, `npm test`, `npm run build` pass. Rolled
    `matchengine-trading-terminal@sha256:123c0c90b9475fce036239be79042d0280c83babfb4aa38690b200fba2be3249`
    through manager `POST /api/v1/trading-terminals/quick-terminal/upgrade` (`Ready` 1/1); headless
    Chrome DOM checks show non-`—` Freeze cells for live perp, delivery and spot rows. Changes
    remain uncommitted.

- **2026-12-23 — Options ledger administrative close for chain rotation (open orders, positions and frozen funds).**
  - **Ledger state machine:** appended `OptionCommand::AdminCloseContract` and
    `OptionOutcome::AdminClosed` (postcard indices stable, snapshot v5 unchanged).
    `OptionState::admin_close_contract` atomically expires every non-terminal order for the contract
    (releasing premium/margin holds, clearing pending cancel/amend state, retiring outbox rows and
    leases, releasing reduce-only reservations), records/reuses one immutable `ExpirySettlement`,
    settles every open long/short position through the existing intrinsic/fee/insurance/shortfall
    waterfall (releasing short margin and positions), removes target gates, sets `Delisted` and
    trims the terminal ring. An explicit positive price wins; otherwise the fresh replicated risk
    checkpoint `underlying_price` is required (stale/missing rejects without inventing a price).
    Retries after terminal close are idempotent no-ops; existing settlements stay authoritative; late
    fills on `Settled`/`Delisted` contracts remain ignored.
  - **Expiry worker / control plane:** `options-expiry` reads `adminClose`/`adminClosePrice` from
    `expiry-N.json` and drives `AdminCloseContract` without waiting for calendar expiry, engine
    cancel grace or a settlement source (checkpoint fallback); worker fingerprinting replaces the
    child when the admin directive changes. `options-cli` gained `admin-close`. `OptionExpiry.spec`
    carries additive `adminClose`/`adminClosePrice`; manager `POST .../chains/{date}/close` accepts
    optional `settlementPrice`, marks the date's `OptionExpiry`, adds `retiredDates`, disables the
    route immediately and keeps the binding/deployment until the ledger is `Delisted`; the operator
    waits for the ledger status summary to confirm every contract `Delisted` (or terminal-ring
    archived) before removing bindings, disabling deployments, draining workers/engines and deleting
    generated CRs/shard. Legacy orphan dates with no generated `OptionExpiry` keep the direct
    cleanup path; duplicate close requests are idempotent no-ops. Docs/runbook/drill updated.
  - **Live OrbStack evidence:** built/rolled `matchengine-k8s-control-plane:0.0.41-rotate4` and
    `matchengine-options-ledger:0.0.41-ledger-close1` through the manager upgrade API. The active
    `qqq-261225` chain stayed 20/20 trading with 20 BFF targets and live positions/holds on
    contracts 1–20 intact (positions 2, holds 40, orders 100,040). Admin-closing all 138 stranded
    `Listed` contracts from retired dates (`261223`/`261224`/`261228` 42 each + `261231`/`270108`/
    `270115`/`270122`/`270129`/`270205` 2 each) through `options-cli admin-close` against the fresh
    replicated checkpoint (`settlement_price` 669.31) moved the ledger to 20 `Trading`, 84
    `Settled`, 264 `Delisted`, 0 `Listed`, 348 settlement records and zero pending outbox, with
    active-chain positions/holds unchanged; ledger/report Ready 1/1.
  - **Checks:** `options_ledger` fmt, clippy (`--all-targets -D warnings`), full `--locked` suite
    (including new state/worker admin-close tests); `k8s_control_plane` fmt, clippy, full `--locked`
    suite and Rust 1.95 `--all-targets --locked` check; `order_system` check; `check-docs.py`,
    `check-pins.py`, `git diff --check`; changes remain uncommitted.

- **2026-12-23 — Market-data retirement memory release and live rotation evidence.**
  - **Resident cleanup:** dynamic discovery retirement now unregisters the disarmed feed `TaskGuard`
    so `/ready.tasks` only lists live feeds, aborts the per-feed global-stop forwarder, drops the
    unused discovery `by_id`/`by_registration` maps, and bounds retired identity tombstones to a
    10-minute TTL and 1,024 entries. History `RemoveSymbol` clears `retry_blocked` and `fenced`,
    releases the per-symbol merge lock, closes/flushes the spool file handle, and drops tap-loss
    attribution alongside the existing writer/status cleanup. Options lifecycle phases retain only
    live symbols and open-interest latest-value replay caches keep only current expiries. Durable
    TDengine bars and the lightweight history query catalogue remain queryable.
  - **Live OrbStack deploy:** built and rolled `matchengine-marketdata:0.0.41-mdmem1` through the
    manager `POST /api/v1/market-data-services/quickstart-marketdata/upgrade` public API; CR
    returned `Ready` with 28 symbols ready. After restart `/discovery/status` reported live=28,
    retired=0 and `/ready.tasks` reported 34 tasks (28 feed tasks) instead of the old process's 126
    tasks (120 feeds, including 92 retired contracts). Staging `qqq-270129` (2 contracts) and a
    follow-on `qqq-270205` (2 contracts) temporarily raised market-data to 30 live feeds; after
    manager close and operator cleanup it returned to 28 live feeds and 28 feed tasks with only 4
    TTL-bounded tombstones, zero queued rows/dropped events, zero worker/BFF/CR/shard leftovers, and
    baseline `qqq-261225` 20/20 restored. The `0.0.41-rotate3` manager/operator roll also returns
    `200 changed=false` for an already-retired date (`270122`); the drill rerun's readiness wait hit
    a delayed third shard pod under 87% node memory, and the script's failure-path restore bug was
    fixed. Market-data fmt, clippy (`--all-targets -D warnings`) and full `--locked` tests (lib 152
    + integration suites) pass; changes remain uncommitted.

- **2026-12-23 — Weekly options rotation drill, administrative cleanup and metadata preservation.**
  - **Manager/operator cleanup:** added
    `POST /api/v1/option-ledger-services/{name}/chains/{date}/close` (typed `confirm`) which removes
    the date's ledger bindings, disables its deployments/routes and records the date in
    `spec.listing.retiredDates`; the operator now sweeps `retiredDates` dates through the same staged
    60 s drain/verify/delete path even when `listing.enabled=false`, `paused=true` or `dryRun=true`
    (workers, targets, feed registrations, engine children, generated CRs and per-date shard; ledger
    history retained). The 261224/261228 orphans were fully cleaned through this path.
  - **Drill-discovered fixes:** CRD updates now preserve existing metadata labels/annotations
    (`update_object` merges prior metadata), preventing manager symbol updates from stripping chain
    labels; shard `--data-retention-days` selection follows the listing policy even while disabled so
    toggling the planner no longer rolls the existing engine StatefulSet; the planner supports
    `cadence: weekly` with `expiryWeekday`, holiday rollback and retired-date slot refill, so a
    retired weekly date does not consume a live slot.
  - **Drill/docs/tests:** added `scripts/options-weekly-rotation-drill.sh` (`status|rotate|restore|verify`)
    and updated options/control-plane/runbook docs and quickstart manifest (`cadence: weekly`,
    `expiryWeekday: friday`). The live OrbStack drill staged `qqq-270122` (2 contracts, per-date shard)
    with zero restarts of 54 pre-existing pods, closed it through the manager endpoint, verified
    worker/ConfigMap/BFF/MDR/shard cleanup and restored the 20-contract `qqq-261225` baseline; earlier
    iterations exposed and recovered `261231`, `270108` and `270115` without touching static chain
    data. `k8s_control_plane` lib tests (456 passed), quickstart tests (15 passed), fmt, clippy
    (`--all-targets -D warnings`), docs/pins and `git diff --check` pass; changes remain uncommitted.
    Live manager/operator run `matchengine-k8s-control-plane:0.0.41-rotate2`.

- **2026-12-23 — `gbpusd` spot close-only recovery.** Both spot ledgers
  (`quick-spot-ledger`, `quick-spot-ledger-1`) had target 1 latched close-only by a router after an
  OOM-killed dispatcher left engine sequence `1633091` unbound past the 5 s grace window during the
  07:10–07:16 UTC memory-pressure storm. The sequence is now bound/filled, cursors match the engine
  tail and outbox/quarantine counts are zero; target 1 was reopened on both ledgers through the
  public console `target-status` API, and `/api/v1/backends` plus `/api/v3/exchangeInfo` report
  `gbpusd`/`GBPUSD` `TRADING`; `LedgerService` returns `Ready`. Follow-ups remain for the unbounded
  router/dispatcher maps, router grace vs dispatcher lease, front-door `X-Console-Action` forwarding
  and lab memory pressure.

- **2026-12-23 — Quickstart single weekly options chain, engine retention cap and TDengine bridge hardening.**
  - **Chain consolidation:** the lab keeps only the 20-contract static weekly chain in
    `quick-options-261225`; generated daily dates `261224` and `261228` are shut down.
    All 84 generated contract symbols were paused through `POST /api/v1/symbols/{name}/shutdown`
    (manager lifecycle API; supervisor mode keeps other children running), and the
    `OptionLedgerService` now carries only the 20 static bindings with `listing.enabled=false`
    and `retiredDates` `261221–261224`/`261228`; the operator drained/pruned the generated
    deployment/route/series/symbol/registration objects and per-date StatefulSets, leaving
    `quick-options-261224`/`261228` `Reserved` with no pods while ledger settlement history
    remains. The BFF `/options/v1/chain` and option targets return 20 contracts.
  - **Engine memory cap:** lowered `quick-options-261225` `quotas.perProcess.maxEvents` from
    `32768` to `4096` through `PUT /api/v1/shards/quick-options-261225`; the operator rolled the
    3 voters one at a time with leadership transfer. Fresh pods use ~620–690 MiB each instead of
    ~1.15 GiB; treated `MemAvailable` recovered from ~0.3 to ~1.3 GiB.
  - **TDengine availability:** raised the IPv4 bridge sidecar limit from `64Mi` to `128Mi` in
    the quickstart and deploy TDengine manifests (Node proxy crashed under query fan-out), restored
    TDengine's minimum accepted `minReservedMemorySize 1024`, and restarted the deployment so the
    sidecar and taosd start together. `/md/ready` reports `store_available=true`, circuit closed,
    and `GET /md/klines?symbol=gbpusd&interval={5m,15m}&limit=500` returns `200` with bar data.
  - **Checks:** `k8s_control_plane --test quickstart` (15 passed), fmt, `scripts/check-docs.py`,
    `scripts/check-pins.py` and `git diff --check` pass; terminal checks from the spot-freeze fix
    remain green. Changes remain uncommitted; the listing planner stays disabled pending weekly
    rotation through the options supervisor.

- **2026-12-23 — spot terminal Freeze estimates after private order patches.**
  - **Root cause:** private `executionReport` / `ORDER_TRADE_UPDATE` frames carry
    no freeze economics, `patchDeskStateOrder` copied the prior `economics` object
    onto amended/replaced rows and left newly seen rows with `economics: null`, and
    `useDesk` only refreshed `/state` on session starts, writes and socket
    reconnects. Rows amended by bots therefore kept stale/blank Freeze values
    until reload despite the BFF returning correct economics.
  - **Fix:** patched rows now drop stale economics unless the order terms are
    unchanged. `useDesk` schedules a coalesced fresh `/state` reconcile after
    private order patches (350 ms trailing debounce, 1.5 s max wait under
    sustained traffic). `OrdersPanel` also computes the spot freeze estimate
    immediately from the patched terms with `lib/deskFreeze.ts` (matching the BFF
    `received`/`quote`/`base` policies) while authoritative economics are
    pending; patched rows preserve snapshot fee metadata.
  - **Tests/docs:** `tests/deskReconcile.test.ts` covers NEW/AMENDMENT patches
    clearing stale estimates followed by fresh state reconciliation, and
    `tests/deskFreeze.test.ts` covers spot freeze rounding, iceberg/taker roles
    and fee policies. `npm run check`, `npm test` and `npm run build` pass.

- **2026-12-23 — transport fan-out startup seed determinism (CI).**
  - **Root cause:** `tests/transport_fanout.rs` republished a `RESET` depth snapshot
    while polling `/ready`. An extra reset already in flight could be processed
    after some clients finished `SUBSCRIBE`, so only those clients received an
    extra `resync` + `depthSnapshot` pair before the load capture and diverged
    in the parity assertion.
  - **Fix:** startup seed snapshots are now `SNAPSHOT`-only for both NATS and
    Aeron runs; the feed ignores duplicate non-reset snapshots once it has seen
    one, while the per-cycle load snapshots still use `RESET`. No wire/output
    format changes were needed; Binance-compatible frame shapes are unchanged.
  - **Checks:** `transport_fanout` passes with and without
    `aeron,aeron-precompiled` (including 20 repeated NATS runs), plus fmt,
    clippy, docs/pins and `git diff --check`.

- **2026-12-23 — Aeron client shutdown handling and teardown race fix.**
  - **Root cause:** rusteron's Aeron C client installs a default error handler that
    calls `exit(EXIT_FAILURE)` when the driver reports `MediaDriver has been
    shutdown`. The market-data source and engine sink never replaced that handler,
    and dropping an Aeron source/test driver could race a still-live client worker,
    intermittently terminating the `market_data_system` Aeron integration binary
    with exit status 1 (observed on GitHub CI).
  - **Fix:** both the market-data source client and the engine Aeron sink now install
    non-exiting handlers that log through `tracing` instead of exiting the process.
    `AeronFrameStream` and `AeronSink` close their channels and wait (bounded) for
    the blocking worker to release its Aeron client before dropping an embedded
    driver. Integration tests install non-exiting client handlers, let driver locals
    drop after clients, and add a regression test proving source teardown joins the
    worker before driver shutdown.
  - **Checks:** `market_data_system` fmt, clippy (with and without
    `aeron,aeron-precompiled`), full `cargo test --locked` (including 45 WS tests),
    `--test aeron` (6 passed) and `--test transport_fanout` (Aeron parity passed);
    `match_engine` fmt, clippy (`market-data-aeron,aeron-precompiled`) and
    `market_data::aeron` tests (2 passed); docs/pins and `git diff --check` pass.

- **2026-12-23 — #64m terminal keyboard/accessibility semantics (complete, P3).**
  - **Options chain grid:** call/put bid and ask price cells are now focusable `<button>`s inside
    the chain's `role="grid"` with a single roving tab stop. Arrow keys move between calls, puts,
    rows and edge cells while skipping unavailable/non-trading cells; Enter/Space selects that
    exact contract side/price; B/S buy or sell the focused call/put contract; C/P select the call
    or put mark for the row; the table exposes keyboard instructions via `aria-describedby`.
  - **Tablists:** workspace, options-bottom, orders/history, expiry, kline/contract interval,
    history and IV-surface tablists now expose `role="tab"`, `aria-selected`, `aria-controls`,
    roving `tabIndex` and labelled `tabpanel` targets with arrow/Home/End activation and focus
    transfer. Shared pure helpers live in `lib/a11y.ts` (`nextTabIndex`, `moveTabFocus`,
    `chainNextCell`, `chainShortcutAction`, `directionWord`).
  - **Charts and SVGs:** main and options charts are focusable `role="img"` regions with dynamic
    keyboard summaries; the main chart Data overlay names `aria-controls`, focuses its table on
    open and restores focus to Data on Escape/close; the options chart adds a summary line and
    collapsible data table; payoff, strategy payoff and IV-surface SVGs are focusable with
    contract/strategy/range summaries. Legends include Up/Down/Flat words and order-book rows
    include ASK/BID tags plus a keyboard-fill price button.
  - **Focus and announcements:** closed mobile spot/perp and options tickets are inert; opening
    a sheet focuses its close control and closing restores focus to the Trade trigger (Escape
    closes the options sheet). The notification popover focuses its controls, closes via Escape
    or Close and restores focus to the bell; the hotkey sheet focuses its close control and
    restores previous focus. `NotificationProvider` mirrors fill, partial-fill, cancel, reject and
    expiry notifications into a polite `aria-live` region even when the popover is closed.
  - **Sizing:** every visible text style is at least 11 px, mobile interactive targets are at
    least 44×44 px (including favorite-strike stars, order-book levels, selects, modals and sheet
    controls), and compact option-chain rows are 48 px. `options-bottom` clickable rows support
    Enter/Space.
  - **Tests/docs/live:** added `tests/a11y.test.ts` (five tests covering roving tabs,
    tablist focus resolution, chain grid navigation, shortcuts, direction words and live
    announcements); `npm run check`, `npm test` and `npm run build` pass. Updated `trading_terminal/README.md`,
    `docs/options/OPTIONS_TRADING_UI.md` §11 and `TODO.md` (active queue now 0 P0 / 6 P1 / 8 P2 /
    16 P3; #64m removed). Built `matchengine-trading-terminal:0.0.41-a11y3` and rolled
    `quick-terminal` through the manager upgrade API to digest
    `matchengine-trading-terminal@sha256:24a92a49...` (`Ready`, 1/1). Headless-Chrome CDP checks
    against the live lab passed: chain arrow/put/call movement and selection, tablist semantics
    and keyboard activation, notification and chart-data focus restore, mobile spot and options
    sheet inert/focus restore, zero visible text below 11 px and zero mobile targets below
    44×44 px, zero console errors. Changes remain in the working tree; no commit or push.

- **2026-12-23 — graceful options expiry retirement, label-driven orphan sweep and quickstart cleanup (complete).**
  - **Label-driven retirement:** the operator discovers generated option dates from
    `matching.io/options-chain`/`matching.io/options-chain-date` labels on `OptionExpiry`,
    `OptionSeries`, `TradingSymbol`, `SymbolDeployment`, `SymbolRoute` and `SymbolShard`, then
    expands catalog references and bindings. A date whose bindings were already removed by a
    manifest re-apply or manual shutdown is still swept. Eligibility requires retention elapsed
    and every contract terminal in the ledger: `Delisted`, `Settled` after the configured
    calendar delist point (worker missed the tombstone because its target/worker was gone), or an
    archived terminal-ring contract after a calendar `Delisted`. A calendar `Delisted` with a
    non-terminal ledger contract never retires.
  - **Staged graceful drain:** retirement removes the date's service bindings, sets its routes
    and deployments `Disabled`, records a drain start on the `OptionExpiry`, and waits a 60 s
    kubelet/ConfigMap/reload grace while the operator reconciles every 2 s. It then verifies the
    live worker ConfigMap has no retired expiry terms or risk `--contract` entries, the
    dispatcher/ingestor and BFF dynamic target ConfigMaps omit the retired contracts/targets,
    `MarketDataRegistration`s are gone, worker-supervisor children have reloaded (no stale
    expiry child or retired risk contract; per-contract workers deleted), and shard supervisor
    `/processes` no longer lists retired engine children (or containers-mode containers are
    gone). Only then does it record the date in the additive `OptionListingSpec.retired_dates`
    (`spec.listing.retiredDates`) field and delete generated deployment/route/series/symbol/
    expiry CRs and the per-date shard (template shard paused, not deleted). PVCs follow the
    existing retention window; ledger settlement/terminal history and LiveContract tombstones
    are untouched. Typed `retiredDates` replaces metadata-only suppression because manager
    catalog writes drop metadata annotations.
  - **Worker/ingestor drain:** `options-ingestor` performs a bounded zero-wait drain of pending
    engine pages for a removed target before dropping its lane; `options-worker-supervisor`
    raises the SIGTERM drain budget for removed/changed children from 5 s to 30 s before SIGKILL.
    The dispatcher already terminalizes cleanup-eligible outbox records for removed targets.
  - **Tests/docs:** `orphaned_option_date_is_discovered_and_retired_without_bindings`,
    `retirement_requires_ledger_delist_and_retention`,
    `retired_dates_come_from_the_listing_spec`,
    `retirement_drain_checks_cover_targets_workers_and_engine_processes`,
    `retired_dates_are_suppressed_from_materialization` and existing quickstart/render suites
    pass; docs updated (`OPTIONS_DAILY_EXPIRY.md` §9.5/§10.3/§13.6/D3, control-plane README,
    KUBERNETES_CONTROL_PLANE, options README, options_ledger README).
  - **Lab cleanup (2026-12-23):** new control-plane operator/manager and options-ledger images
    deployed on OrbStack `match-quickstart`. The staged sweep retired `qqq-261221` and
    `qqq-261222`; the pre-expiry administratively closed `qqq-261223` (already zero engines,
    paused shard, no bindings) was removed after drain and all three dates recorded in
    `spec.listing.retiredDates`. Deleted 9 retained PVCs for the three dates; ledger retained
    all 356 contract history records; `OptionLedgerService` Ready 1/1 with 104 bindings/104
    MDRs, active chains `261224`/static `261225`/`261228` Ready, worker supervisor 5/5 children
    healthy and no new OOM events.

- **2026-12-22 — #67c order-entry critical-path audit and hop removal (complete).**
  - **Symbol-config cache:** `EngineBackend` now caches replicated `symbol_config`
    for 1 s under a fetch-coalescing lock, never caches errors, and clears the
    cache after a `ConfigureSymbol` write attempt. This removes a per-placement
    engine `Read`; test `state::tests::symbol_config_cache_reads_once_until_ttl_or_configure`
    covers `ConfigureSymbol` invalidation, TTL expiry and fail-closed read after
    node shutdown.
  - **Mark/config caches:** perp and delivery `MarkClient`s cache successful HTTP
    mark reads for 50 ms under a per-client lock (errors/404s never cached); every
    guard still rechecks health, timestamp freshness, positive mark, price band,
    delivery provenance and deviation, and the ledger repeats its gate. Added perp
    and delivery mark-cache tests and adjusted the deviation test for the TTL.
    Perp `instrument()` (immutable after configure) is cached for 1 s; delivery
    `contract()` caches a Trading contract for 250 ms and refreshes non-Trading
    statuses immediately.
  - **Options contract/target-status RPCs:** `contract_fresh()` and
    `target_close_only()` coalesce concurrent arrivals by arrival time without
    stale reuse after a completed read. Order entry uses a 250 ms contract cache
    only while status accepts new risk/reduction and a 250 ms open-target gate
    cache (closed gates always re-probed); quote/margin runs the fresh
    coalesced path. The ledger `PlaceOptionIntent` gate remains authoritative;
    close-only/reduce-only and batch option tests pass.
  - **Shared NATS KV rate-limit CAS:** same-pod concurrent same-key charges are
    coalesced by a per-key queue into one `KeyWindow` read + CAS create/update,
    preserving per-request results, headers, violations and degradation fallback;
    one `yield_now` lets runnable same-worker tasks join the batch. Test
    `shared_store_coalesces_concurrent_charges_into_one_cas_batch` proves 32
    concurrent charges use 2 KV ops and return usages 1..=32; existing multi-pod
    aggregation/degradation tests pass. The CAS hop is explicitly kept for
    cross-replica quota correctness.
  - **Batch reservation / deferred items:** confirmed `LedgerEnforcement::place_intents`
    already sends one `SubmitBatch` per shard from the batch endpoint and removed
    the stale open bullet. Explicitly deferred single-order place+bind collapse
    (needs engine sequence preallocation/protocol change) and kept fresh phase
    probes and durable-fsync policy unchanged.
  - **Evidence (local loopback reference M4, single-node inline BFF 5,000/s):
    `bff_total` P50/P99 3.41/10.49 ms → 1.84/4.72 ms; BFF residual
    (`bff_total` − `bff_engine_write`) P50 ~1.84 ms → ~0.39 ms; client service
    P50/P99 3.67/11.29 ms → 2.13/5.16 ms. Ledger-only stack P50 remained
    ~14.68 ms dominated by ~12.6-13.6 ms outbox/dispatcher poll wait.**
  - **Docs/verification:** added audit, measurements, caveats and remaining
    follow-ups to `docs/ORDER_SYSTEM_BENCH.md`; updated TODO active queue and
    counts (now 0 P0, 6 P1, 8 P2, 17 P3). Order-system `cargo test --locked`:
    201 passed, 2 ignored plus drain; fmt/clippy `-D warnings` pass. Changes
    remain uncommitted with the prior #67a/#18c/#13b work.

- **2026-12-22 — #67a per-hop latency budget and tail/load-band study (complete).**
  - **Instrumentation:** added `shared/service/src/latency.rs` with lock-free fixed-bucket
    histograms (496 buckets: exact 0 and 1..7 ns, eight sub-buckets per power of two) and hop
    definitions for engine HTTP/gRPC edge/egress, Raft `client_write`/unary append, WAL
    append/fsync, state-machine apply, market-data tap/process/publish, and BFF total/engine-write/
    ledger-command/outbox-wait. Wired `LatencyMetrics` through node app state, `LogStore`,
    `StateMachineStore`, market-data tap/processor, gRPC app/Raft servers, and BFF `DemoApp`,
    `EngineGrpcClient`, `LedgerEnforcement`. Added engine `GET /latency/status` (full bucket
    snapshot), `latency` in engine `/metrics`, BFF `/latency/status`, and
    `order_latency_*` Prometheus series in BFF `/metrics`.
  - **Benchmarks:** extended `match_engine/benches/e2e.rs` with P50/P90/P99/P99.9/max,
    completion-second load buckets, worst-second selection, timed `--burst` microbursts,
    `--market-data` wire-encode sink, `--grpc` edge, `--ordering` public-vs-private sink timing,
    and `--bff` sustained loads with BFF/engine hop diffs; shared helpers in
    `benches/latency_support/mod.rs`. Extended `cluster_e2e` with P90/P99.9 and per-voter
    per-hop snapshot diffs; added P90/P99.9 columns to `read_e2e`. Added
    `scripts/bench_order_system.py load` (1-second buckets + BFF/engine hop diffs, noting the
    Python client is low-rate) and P90/P99.9 output to its existing rows.
  - **Evidence (reference Apple M4 arm64, Rust 1.100.1, loopback, release, single local runs):**
    - Engine HTTP 5,000 writes/s no-fsync: P50/P90/P99/P99.9/max client open-loop+burst
      3.09/4.30/5.47/12.86/13.14 ms (service 1.43/2.44/3.57/5.22/7.56 ms); worst second =
      microburst second (P99 12.88 ms, P99.9 13.09 ms), next second recovered to P99 5.48 ms;
      `raft_client_write` P50 721 µs, WAL append P50 45 µs across 2,884 batched appends,
      apply P50 0.90 µs, market-data publish P50 175 ns.
    - Engine gRPC 5,000/s: P50/P90/P99/P99.9/max 3.97/5.30/6.60/7.54/7.76 ms; worst second 10
      P99 7.40 ms; `grpc_total` P50 491 µs, edge/egress P50 575 ns/1.54 µs, apply 1.02 µs.
    - Matched-load 200/s fsync A/B: every-append service P50/P99 7.74/12.52 ms, WAL append and
      fsync P50 3.93 ms; no-fsync control service P50/P99 0.69/1.57 ms, WAL append P50 49 µs.
    - BFF inline 5,000/s: client service P50/P99/P99.9 3.67/11.29/16.96 ms; `bff_total` P50
      3.41 ms, `bff_engine_write` P50 1.57 ms, engine `grpc_total`/Raft wait P50 590 µs, apply
      0.64 µs; worst second 5 P99 23.98 ms, burst second 6 P99 23.87 ms, second 7 recovered
      to P99 6.09 ms.
    - BFF ledger/outbox 500/s: `bff_total` P50 14.68 ms, `bff_outbox_wait` P50 12.58 ms,
      `bff_ledger` P50 917 µs, engine write `grpc_total` P50 61 µs, apply 1.66 µs; worst second
      0 P99 39.79 ms.
    - Public-vs-private ordering (200 idle sequential orders): 200/200 public-first; median
      earliest public frame minus private completion −36.58 µs, lifecycle −36.38 µs (same-process
      `Instant`; not wire/passive tap).
    - Replica/voter symmetry (4 in-process no-fsync voters): followers 2/3 matched at P50/P99
      for WAL append (8.19/61.4 µs) and apply P50 (511 ns); leader apply P50 479 ns, P99 9.22 µs;
      one shared 2.88 ms WAL bucket outlier on voters 2/3; unary `raft_append_rpc` zero because
      steady-state replication uses `AppendStream`.
  - **Caveats recorded in `docs/PERFORMANCE.md`:** local `Instant` timers only (no PTP/passive
    tap/eBPF/bare metal/cross-host); bucket quantiles and interval maxima are upper bounds; no
    CPU pinning on macOS; in-process engine benchmarks share node/generator CPU; single runs, not
    confidence intervals; BFF stacks were single-node periodic-60s engine fsync + ledger
    `--wal-sync false`; market-data sink is wire-encode+discard; public/private ordering tested
    idle only. Full external-clock/passive-tap/multi-host evidence remains #10/#67b.
  - **Docs/queue:** documented measurements, commands and caveats in `docs/PERFORMANCE.md`;
    added engine `/latency/status` + latency metrics to `docs/API.md`; BFF `/latency/status` +
    `order_latency_*` series to `docs/API_REFERENCE.md` and `order_system/README.md`; added
    `test_latency::per_hop_latency_histograms_and_status`; removed #67a from TODO active queue
    (now 0 P0, 6 P1, 9 P2, 17 P3). Changes remain uncommitted.

- **2026-12-22 — #18c real NATS/Aeron ingestion fan-out parity (complete).**
  - **Shared transport harness:** added `market_data_system/tests/transport_fanout.rs`.
    It offers a deterministic four-stream load (trade, bookTicker, kline and 20-level reset depth
    snapshots) through real `NatsSource`/`AeronSource` ingestion into eight WebSocket clients and
    asserts exact per-stream frame parity, byte counts, `frames_encoded`/`published`, queue bounds
    and zero decode/source-loss/gap/broadcast-lag/1013 counters. `NATS_URL` selects a real NATS
    server; the default path uses an in-process Core protocol broker for CI. `CI` gains a
    `marketdata-aeron` step running the combined NATS/Aeron parity test.
  - **Fragmented Aeron snapshot fix:** the 20-level (~1.5 KiB) snapshots exposed that
    `AeronSubscription::poll_fn` delivered raw MTU fragments to `wire::decode`, causing every
    fragmented snapshot to fail decoding and gating the feed. `AeronSource` now attaches an
    `AeronFragmentAssembler` handler per stream subscription (rebuilt on source restart) and
    decodes only complete messages; `tests/aeron.rs` adds
    `fragmented_aeron_snapshot_is_reassembled_before_decode`.
  - **Evidence:** default 8 clients × 256 cycles passed with 10,240 fanout frames,
    421,158 B/client, max frame 1,237 B; scaled 8 clients × 2,048 cycles against a real
    `nats:2.11-alpine` server and embedded Aeron driver passed with 81,920 frames,
    3,387,836 B/client, max frame 1,238 B, exact NATS/Aeron payload and shape equality, zero
    error/gap/loss/lag counters. Debug-test timings and reproduction are in
    `docs/PERFORMANCE.md`.
  - **Verification:** market-data fmt, default and Aeron-feature clippy/tests, real-NATS parity
    run, docs/pins checks. TODO active queue updated to 10 P2 items.

- **2026-12-22 — #13b single-node multi-subscriber feed parity (complete).**
  - **Embedded-driver coverage:** `market_data_system/tests/aeron.rs` starts two service instances
    on one node against the same Aeron driver, subscribes both to the fast trade WebSocket,
    publishes a 256-trade burst, and asserts byte-identical ordered frames, zero
    decode/source-loss/gap/broadcast-lag counters and healthy per-instance metrics.
  - **Linux external-driver/multicast lab:** `scripts/aeron-linux-lab.sh multicast` is updated to
    mirror the production receiver split: the engine publisher keeps `interface=lo`, both service
    subscribers omit `interface=` and bind the wildcard address, and two independent driver
    processes are driven with a 300-order crossing burst. The harness captures both WebSocket trade
    streams and asserts 300/300 byte-identical frames with zero decode/loss/gap/broadcast-lag
    counters; the existing depth-snapshot, metrics-advance and peer-kill checks remain.
  - **Verification:** `cargo test --manifest-path market_data_system/Cargo.toml --features
    aeron,aeron-precompiled --test aeron --locked` (5/5), Aeron-feature clippy, fmt, full default
    and Aeron-feature market-data test suites pass. TODO queue updated to 10 P2 items after #18c;
    docs (`MARKET_DATA_PLAN`, `AERON_SOLUTION`, `AERON_K8S_MESSAGE_BUS`, `ORBSTACK_LAB`, `TESTING`,
    market-data README) record the coverage.

- **2026-12-22 — Full OrbStack rollout of `9a3405f` images and delivery-feed fix.**
  - **Build/rollout:** rebuilt all nine images from the committed tree through
    `scripts/publish-images.sh --build` (control-plane `1b1c9acf…`, raft `734ed017…`,
    market-data `c3c51139…`, order-system `60145c8c…`, spot `3ba01814…`, perp `0f2ad87a…`,
    options `de5094b5…`, delivery `bce78acb…`, terminal `215df64b…`) and rolled them through the
    manager/operator: control-plane manager/operator bootstrap, manager API upgrades for
    `quickstart-marketdata`, `quick-orders`, both spot ledgers, both perp ledgers, options and
    delivery ledgers, terminal, and active engine shards; static router/pricer Deployments were
    updated to the new digests. Updated the `MarketDataService` spec via the manager API to drop
    the old explicit delivery feed groups/mark sources and updated `quick-delivery` with the new
    NATS publisher fields.
  - **#66e fixes found by live rollout:** delivery `MarketDataRegistration.feed.wire_version`
    now uses the engine shard release (`7`) rather than the delivery-ledger release (`1`), and
    the quickstart delivery supervisor uses its own NATS prefix
    `md.quickstart.quick-delivery` instead of colliding with the options chain prefix
    `md.quickstart.quickstart-marketdata`. Updated `render.rs`, quickstart tests and manifests;
    rebuilt/rolled the control-plane and restarted market-data to clear the collision quarantine.
  - **Verification:** all active CRs report `Ready`, every active pod runs the new digest,
    `MarketDataService` and `OptionLedgerService` are `Ready` (delivery/options feeds healthy),
    the manager reports validation 0 errors, and the terminal/BFF/control-plane endpoints stay
    healthy. `cargo test --test quickstart` (15/15) passes. Hotfixes committed as `f696988`.

- **2026-12-22 — #60s terminal image rollout and Quickstart TradingTerminal CR migration.**
  - Built `matchengine-trading-terminal:0.0.41` through
    `scripts/publish-images.sh --only matchengine-trading-terminal` from the #60s tree
    (`manifest list sha256:b67c63fd...`, 715 kB bundle `assets/index-CBAE9lZe.js` + 85.6 kB CSS)
    and migrated the live `match-quickstart` terminal from the static Deployment/Service/Ingress
    to the operator-managed `TradingTerminal` CR `quick-terminal`.
  - **Quickstart manifests/tests:** replaced the static `quick-terminal` Deployment/Service in
    `k8s_control_plane/deploy/quickstart/platform.yaml` and its static Ingress in `ingress.yaml`
    with a `TradingTerminal` CR (`cell: quickstart`, `ingress: terminal.match-quickstart.example`,
    quickstart market-data/order-BFF upstreams); the operator now renders the Deployment with
    `maxUnavailable: 0`/surge, Service, PDB, HPA, Ingress and NetworkPolicies. Updated
    `tests/quickstart.rs` to parse/render the CR and assert the terminal Ingress/Deployment;
    quickstart tests pass (15/15).
  - **Live rollout/verification:** created the CR through the manager public API
    (`POST /api/v1/trading-terminals`, image pinned by digest
    `matchengine-trading-terminal@sha256:b67c63fd...`); the operator reconciled
    `phase=Ready`, `1/1` replicas ready, and the existing Service/Ingress were adopted while the
    static Deployment was removed. Manager detail reports validation with no errors or warnings;
    `http://127.0.0.1:8080/healthz`, order BFF `/health` and control-plane `/api/v1/health` are
    healthy, and the manager catalog now reports 1 `TradingTerminal`. Headless-Chrome DOM checks
    on live `/`, `/options` and `/wallet` showed chart indicator controls, option contract
    search + favorite filter, and wallet hide-zero + transfer copy controls; all quickstart
    pods remain Ready.
  - **Preserved:** all rollout changes remain uncommitted; no push performed.

- **2026-12-22 — #60s trading-terminal P3 enhancement slice (partial; #60s stays open).**
  - **Charting:** added `lib/indicators.ts` pure SMA(7/25), EMA(12/26), Bollinger(20, 2σ) and VWAP
    calculations; `Chart.tsx` now paints toggled overlays, remembers enabled indicators in
    `localStorage`, shows a crosshair/last-bar OHLCV legend, plots both mark and index price lines
    with their own autoscale range, supports 30m bars (alongside the existing intervals), adds an
    in-place fullscreen mode and provides a recent-bars data-table region plus an aria chart
    description. New `indicators.test.ts` and persistence coverage.
  - **Options:** added pure `lib/optionsSearch.ts` (symbol/strike/side/date/contract-id search,
    expiry scoping and exact resolution) and `lib/optionsFavorites.ts` (per-underlying canonical
    favorite strikes persisted safely); the options header now has a direct contract search
    input/datalist and favorite filter, and chain rows show star toggles plus a favorites-only
    filter. New `optionsSearch.test.ts` and `optionsFavorites.test.ts` suites.
  - **Wallet:** added `lib/walletView.ts` exact-zero balance helpers and `lib/clipboard.ts` copy
    helper with fallback; the wallet keeps a persisted hide-zero-balances toggle across spot,
    perp, delivery and options cards and adds copy buttons for transfer IDs. New
    `walletView.test.ts` and persistence assertions.
  - **Docs/checks:** updated `trading_terminal/README.md` and `TODO.md` (slice landed, parent
    remains open). `npm run check`, `npm test` (all suites including new ones) and `npm run build`
    pass; `scripts/check-docs.py`, `scripts/check-pins.py` and `git diff --check` pass.

- **2026-12-22 — Delivery futures P2 follow-ups: quarterly planner, projections and backup kind (#66d/#66e/#66f).**
  - **Quarterly listing/rollover planner (#66d):** added pure `delivery_plan.rs` (last-Friday
    Mar/Jun/Sep/Dec UTC expiry calculation, deterministic monotonic contract/symbol ids from
    `epochYear`, dated slugs such as `btcusd-261225`, packed-supervisor slot selection,
    current/next contract specs and rollover detection) and `delivery_chain.rs` (materializes
    `TradingSymbol`/`SymbolDeployment`/`SymbolRoute`, preserves static contracts, updates
    `DeliveryLedgerService.spec.contracts` for `BTCUSD_QUARTER`/`BTCUSD_NEXT_QUARTER` alias
    rollover and returns obsolete generated symbols for retirement). Wired
    `materialize_delivery_chains` into the operator reconcile (respecting pause/`dryRun`),
    allowed empty static contracts when `spec.listing.enabled`, and validated listing calendar,
    epoch/id bounds and supervisor shard placement in `validate.rs`/API.
  - **Billboard projections (#66e):** added `LiveProduct::Delivery`, delivery terms
    (expiry/last-trade/settlement/cutoff/window, multiplier, fees, contract type/alias) and
    `LiveContract` projection with ledger binding, engine/feed-ready gates and tombstone
    retention; added one `MarketDataRegistration` per delivery contract and product classification
    in `feed.rs`; the market-data renderer derives delivery mark sources and egress from
    `DeliveryLedgerService` cells; quickstart pins `quick-delivery` NATS prefix/stream base and
    drops explicit delivery feed groups/mark sources; `market_data_system` accepts product
    `delivery` registrations.
  - **Backup/restore kind (#66f):** added `BackupTargetKind::DeliveryLedger` with
    `match-delivery-ledger` PVC selectors/labels, `delivery-ledger`/`delivery` query aliases,
    CLI/API/status handling and `delivery_ledger_service_not_found` errors; added backup unit/API
    tests and a `backup-verify`/restore-drill bundle test covering a delivery catalog with
    `MRDLVSNAP` snapshot metadata. Updated delivery/control-plane/billboard/etcd/runbook docs and
    `TODO.md` (closed `#66d`–`#66f`; active queue 6 P1 / 12 P2 / 17 P3 including the new `#67`
    latency backlog).
  - **Checks:** `cargo fmt`, `clippy --all-targets --locked -D warnings` and `cargo test --locked`
    for `k8s_control_plane` (447 lib + 9 bin + 5 backup_bundle + 4 backup_cronjob + 15 quickstart)
    and `market_data_system` (all suites); Rust 1.95.0 `cargo check --all-targets --locked` for
    both; `scripts/check-docs.py`, `scripts/check-pins.py` and `git diff --check`.

- **2026-12-22 — Deribit latency investigation review and #67 performance backlog.**
  - Reviewed `docs/DERIBIT_LATENCY_INVESTIGATION.md` with a subagent and added parent `#67`
    (latency measurement, tail budgets and hot-path performance) to `TODO.md`: `#67a` per-hop
    budget/tail/load-band study, `#67b` tail-oriented load-band/microburst regression suite,
    `#67c` order-entry critical-path audit/hop removal, `#67d` pre-margin/risk-bypass product
    evaluation, and `#67e` optional low-latency deployment profile validation. Cross-referenced
    `#10/#15/#25/#27/#30/#63n/#66c` and recorded measurement/security/availability caveats
    (no P999 claim, no exchange-side headline comparison, no speed bump/TLS removal as default
    performance commitments).

- **2026-12-22 — Raft edge-case acceptance evidence and scenario fidelity (#26).**
  - Added `scripts/raft-edge-acceptance.py`: runs all 20 matrix cases in
    isolation (`--exact --test-threads=1`, E19 under `--features async-wal`),
    repeats P1 cases E06–E12 ten times while collecting their
    `E## recovery_ms` markers into p50/p99, and runs the full cluster suite
    under `--test-threads=4`.
  - Scenario fidelity: added the debug-only per-node `PartitionControl`
    (`MatchEngineNode::partition_raft()/heal_raft()`) shared by the gRPC client
    factory and server, including per-request checks on open append streams
    and snapshot chunks. E02 now has a live-partition test in addition to the
    stale-restart PreVote test: the majority elects a higher-term leader and
    commits 10 more orders, the isolated leader rejects local writes and keeps
    sequence 20, and healing produces no term bump with identical sequence-31
    tapes/books. Converted E06's live case to four real no-fsync binaries
    (verifying the unset `RAFT_WAL_FSYNC_MS` → `min_voters=4` wiring), added a
    real four-process SIGKILL/restart grid test for E20 with one truncated
    unsynced tail, and moved the shared `ChildGuard`/process/health helpers
    into `tests/cluster/common.rs`.
  - Recorded acceptance evidence in `docs/RAFT_EDGE_CASE_TEST_MATRIX.md` §9:
    24/24 isolated test runs covering E01–E20 pass, full cluster suite passes
    with `--test-threads=4` (56.1 s locally), E19 passes feature-gated under
    one and four threads, and P1 70/70 repeats pass. Local recovery p50/p99
    (ms): E06 5.071/7.055, E07 169.480/226.018, E08 2.627/3.087,
    E09 238.336/290.040, E10 2447.568/2653.243, E11 29.305/40.792,
    E12 269.162/284.337. Resolved the matrix open questions (binary four-voter
    floor, symmetric E02 partition, fatal E11 fsync failure, E20 process grid).
  - Updated `docs/TESTING.md`, `docs/RAFT_REVIEW.md` and `TODO.md` (closed
    #26; active queue now 6 P1 / 13 P2 / 14 P3). Checks: match_engine fmt,
    clippy and tests, Rust 1.95.0 all-targets check, `scripts/check-docs.py`,
    `scripts/check-pins.py` and `git diff --check` pass.

- **2026-12-22 — Perpetual V1 contract sign-off, capacity budget and versioned spec (#46a).**
  - Added [`docs/perp/PERPETUAL_V1_CONTRACT.md`](./perp/PERPETUAL_V1_CONTRACT.md) as the
    signed-off `perp-v1.0` product contract: decisions D1–D21 (including the remaining D3, D5, D7,
    D9, D10, D12–D17 and D20), V1 API scope, versioning policy, wire v8/snapshot v9 release
    contract and explicit deferrals (D19 portfolio margin, D15 compliance, hedge mode/inverse/
    multi-collateral, remaining `#43e` user-range migration). Added
    `matchengine_perp_ledger::V1_CONTRACT_SPEC_VERSION = "perp-v1.0"` in `perp_ledger/src/lib.rs`
    and corrected current snapshot documentation to v9.
  - Published [`docs/perp/PERPETUAL_CAPACITY_BUDGET.md`](./perp/PERPETUAL_CAPACITY_BUDGET.md):
    1M open positions / 1M USDT funded users per cell, ≤3.5 GiB live heap planning envelope,
    ≤256 MiB snapshot cap (49.6 MiB measured at 1M positions), ≤5 s restart, fill apply p99
    <10 µs entry target (measured ~1.1–1.6 µs), 100k liquidation drill p99 ≤50 µs / drain ≤2 s,
    10k-position funding chunks, per-cell read budget 256/4,096/100,000 units, zero mark bytes on
    normal fills/placements with optional ~60 s checkpoint, WAL/snapshot/retention caps and the
    80% split trigger. `100k fills/s/cell` is recorded as a multi-host validation target (`#10`),
    not a V1 single-host commitment.
  - Updated `docs/perp/PERPETUAL_DESIGN.md` decision/workstream statuses, `PERPETUAL_SCALE_AUDIT.md`
    disposition, `docs/perp/README.md`, `perp_ledger/README.md`, root EN/CN README doc links and
    `TODO.md` (closed `#46a`; active queue now 6 P1 / 14 P2 / 14 P3). Kept D19, D15 and the
    deferred user-range routing/migration pieces out of the V1 sign-off.
  - Checks: `cargo fmt`, `cargo clippy --all-targets --locked -- -D warnings` and
    `cargo test --locked` for `perp_ledger`; `cargo check --all-targets --locked` for order system
    and `perp_ledger` on Rust 1.95.0; `scripts/check-docs.py`, `scripts/check-pins.py` and
    `git diff --check`.

- **2026-12-22 — Ledger zero-copy envelopes, pooled wire buffers and optional dedicated Raft runtime (#41c).**
  - **Shared wire (`shared/ledger-kit/`):** `WireCodec` now writes postcard directly into the
    destination `Vec` through a local `Flavor` (format pinned identical to `postcard::to_stdvec`,
    destination cleared on error while retaining capacity) and adds a sharded bounded `BufferPool`
    (default 64 idle buffers × 256 KiB) whose `Bytes` owner recycles the allocation when an RPC
    response/request is dropped. Wire and snapshot versions are unchanged.
  - **gRPC APIs/clients (`ledger`, `perp_ledger`, `options_ledger`, `delivery_ledger`):** API
    proto `bytes` fields now generate `bytes::Bytes` (prost `.bytes(".")`), so tonic/prost decodes
    by slicing its frame buffer instead of copying into `Vec`; pooled encode replaces per-RPC
    `Vec::with_capacity` payload buffers, batched commands/responses are `Vec<Bytes>`, and client
    retries clone `Bytes` instead of `Vec::to_vec`/buffer clones. Raft gRPC envelopes also use
    `Bytes` and snapshot chunks slice the shared `Arc<[u8]>` instead of allocating a `Vec` per
    chunk.
  - **Dedicated runtime:** `matchengine-ledger-kit::runtime::build_raft` gives all four ledger
    binaries the engine's opt-in `RAFT_CORE_WORKERS` dedicated OpenRaft runtime; unset/`0` keeps
    the shared runtime default.
  - **Measurements (Apple-silicon host, Rust 1.100.1, release bench profile):** `ledger` `wire`
    baseline → after: postcard command encode 16.4 → 13.5 ns/decode 29.2 → 28.7 ns; response encode
    19.0 → 17.2 ns/decode 33.0 → 28.6 ns; prost `vec` vs `bytes` envelope decode 44.9 → 11.0 ns
    (4.1x); pooled `Bytes` encode 44.9 ns vs `Bytes::from(Vec)` 46.0 ns. `grpc_accounts` 1M reads
    / 100k writes: baseline → shared → `RAFT_CORE_WORKERS=2` `GetAccount` p50/p99
    54.08/279.71 → 43.88/149.33 → 37.75/111.54 µs (RPS 13,507 → 17,604 → 23,520); `Submit`
    p50/p99 114.25/391.67 → 89.88/367.75 → 94.13/306.75 µs (RPS 7,129 → 8,694 → 9,144). At 8
    clients shared wins (read 34,040 vs 30,529 RPS; write 9,688 vs 7,354 RPS), so shared stays
    default. Snapshot size 57,900,983 bytes and seq 2,100,000 unchanged. Recorded in
    `docs/PERFORMANCE.md` and `docs/zh-CN/PERFORMANCE.md`.
  - **Docs/checks:** updated `TODO.md` (closed #41c), `README.md`/`README_CN.md` runtime notes,
    `ledger/README.md`, `perp_ledger/README.md`, `options_ledger/README.md`,
    `delivery_ledger/README.md`, `docs/ORDER_SYSTEM_BENCH.md`, `docs/SHARED_COMPONENTS.md`;
    `scripts/check-docs.py`,
    `scripts/check-pins.py`, `git diff --check`, fmt/clippy/tests for shared, ledger, perp,
    options, delivery and order_system, and Rust 1.95.0 `cargo check --all-targets --locked` for
    shared, ledger, perp, options, delivery and order_system all pass.

- **2026-12-22 — Raise Rust MSRV to 1.95.**
  - The locked dependency graph (`lock_api@0.5.0`, `parking_lot@0.13.0`,
    `parking_lot_core@0.10.0`) requires Rust 1.95, so the CI MSRV job and all crate
    `rust-version` fields moved from 1.89 to 1.95 (including `order_system`/fuzz declarations),
    with the `dtolnay/rust-toolchain` pin updated to the 1.95.0 commit.
  - Updated `AGENTS.md`, EN/CN README badges and prerequisites, runbooks, `k8s_control_plane`
    README and market-data/order-system/decimal docs; Rust 1.95 MSRV `cargo check --locked`
    checks pass for `shared`, `match_engine`, `k8s_control_plane` and `delivery_ledger`.
  - Ran `cargo update` across every standalone crate/workspace (`shared`, engine/fuzz, spot/perp/
    options/delivery ledgers, order system, market data and control plane) to select the highest
    Rust 1.95-compatible lockfile versions (`tokio` 1.55, `actix-web` 4.24.2, `tonic` 0.14.11,
    `serde` 1.0.230, `aws-lc-sys` 0.48.0, `kube` 5.3.0, `lock_api` 0.5.0, etc.). The kube 5.3
    upgrade resolves RUSTSEC-2026-0600, so the local `.cargo/audit.toml` ignore was removed.
  - Removed the `openraft-legacy` dependency from the engine, `shared/ledger-kit` and all ledgers.
    The gRPC wire mirror now carries OpenRaft's native `StreamAppendResult` directly (hard
    cutover; no local compatibility shim), documented in `ledger/README.md` and
    `docs/SHARED_COMPONENTS.md`; lockfiles no longer include `openraft-legacy` or its exclusive
    transitive dependencies.

- **2026-12-22 — Delivery/options live-safety fixes, delivery console branding and digest rollout.**
  - **Delivery mark fail-closed (`delivery_ledger/`, `order_system/`):** `delivery-mark --live`
    no longer falls back to `mockIndex`; fetch failures publish an unhealthy error view (preserving
    the last positive index), skip settlement sampling/checkpoints, and a defensive publisher gate
    rejects healthy live observations without non-mock provenance. `MarkView` carries `live`,
    the liquidator halts without live provenance, the BFF `guard_order` rejects live mock-only or
    empty-source marks and enforces `maxMarkDeviationBps` against the last accepted mark, and the
    ledger checkpoint gate adds `DeliveryErrorCode::MarkDeviation` (with a 5-minute re-anchor
    window). Offline deterministic `mockIndex` mode remains supported.
  - **Delivery reduce-only fee-only holds (`order_system/`, `delivery_ledger/`):**
    `estimate_delivery_ticket_economics`/`estimate_delivery_contract_ticket_economics` accept
    `reduce_only`, `place_delivery`/`preview_freeze` pass the ticket flag, and the ledger's
    shared `required_order_hold` computes/validates the required hold before the available-balance
    check and stores only the fee reserve for reduce-only place/conditional/amend. Regression
    tests cover underfunded/fee-only placement, conditionals, amend, and exact release.
  - **Options expired-chain cleanup (`options_ledger/`):** target-filtered outbox claims and
    `AwaitPending` include halted/settling/settled/delisted or past-`last_trade_ts` contracts even
    when their target was removed; the dispatcher terminalizes those records without an engine
    write (`CancelOptionOrder`/`RejectOptionOrder`/`ExpireOptionOrder`) and releases holds/outbox.
    `options-expiry` re-reads the ledger contract catalog every 30 s and adopts missing
    near/past-cutoff contracts. Tests cover removed-target pending submit/cancel cleanup and
    expired-worker discovery/settlement.
  - **Delivery console branding:** the shared read-only ledger console (`ledger/web/console-lite/`)
    now distinguishes `delivery` alongside options/perp, rendering the **Delivery futures ledger**
    title/browser title, delivery contract table (alias/type/expiry/status/tick/leverage), cards,
    contract labels and lookup hint; perp/options behavior is unchanged.
  - **Options-chain recovery and live rollout:** `options_chain`/`options_plan` recovery keeps
    active generated bindings and freezes paused generated dates while pruning stale bindings, so
    `scripts/quickstart-orbstack.sh up` completes with the 62 active QQQ contracts (20 trading + 42
    listed). Rebuilt images (`matchengine-raft`, market-data, order-system, spot/perp/delivery/options
    ledgers, control plane) were rolled through the manager's digest-pinned upgrade API for every
    CRD-managed quickstart cell; all 46 managed pods reached Ready on the new digests, the
    delivery console and preserved ledger/spot/delivery state were verified, and validation
    warnings dropped from 24 to 12.
  - **Docs/cleanup:** updated EN/CN READMEs, `order_system`, `delivery_ledger`, `options_ledger`,
    `docs/delivery`, `docs/options/OPTIONS_DAILY_EXPIRY.md`, `docs/API_REFERENCE.md`, `TODO.md`
    and control-plane model comments; removed the three resolved 2026-12-22 report scratch files.
  - **Checks:** `delivery_ledger` (58 lib + bin tests), `options_ledger` (93 lib + integration
    suites), `order_system` (198 + 2 ignored), `k8s_control_plane` (437 lib + 9 CLI + integration),
    fmt/clippy across affected crates, terminal check/test/build, full local CI matrix,
    `scripts/check-docs.py`, `scripts/check-pins.py` and `git diff --check` pass.

- **2026-12-22 — Delivery futures control-plane GUI, global search and Rust crate version `0.0.21`.**
  - **Embedded GUI (`k8s_control_plane/static/index.html`):** added the ninth top-level
    **delivery** view with cells, voters, contract rows (alias, dated symbol, expiry, status, mark,
    leverage, target/contract), worker-supervisor children, collateral asset/escrow, phase,
    conditions, manifests/console links and guarded upgrade/rollback/pause/resume/CR-editor/delete
    actions; the backup column shows `not configured` until the delivery backup kind lands. Order
    system targets now render the product badge plus delivery contract/expiry/ledger/mark metadata,
    and the header stats count delivery cells.
  - **API/catalog:** `/api/v1/search` now returns grouped delivery-ledger hits; `symbolLabels`
    maps delivery contracts to canonical dated labels such as `BTC-USD-261225`. Docs (EN/CN
    READMEs, control-plane README and delivery/Kubernetes docs) updated to match.
  - **Versions:** all Rust crates (including shared, fuzz, perp/options/delivery ledgers) and
    every `Cargo.lock` moved to `0.0.21`; `trading_terminal/package.json` and quickstart image
    tags remain `0.0.41`.
  - **Checks:** `k8s_control_plane` fmt, clippy and full tests pass; `scripts/check-docs.py` and
    `git diff --check` pass.

- **2026-12-21 — Delivery futures V1 end to end (#66a/#66b; workers, BFF, terminal, control plane, quickstart and docs).**
  - **Ledger and workers (`delivery_ledger/`):** added `delivery-dispatcher`, `delivery-ingestor`,
    `delivery-bridge`, `delivery-mark`, `delivery-expiry`, `delivery-liquidator` and
    `delivery-worker-supervisor` alongside the wire v1 / snapshot v1 (`MRDLVSNAP`) ledger; inverse
    margin/PnL, D21 posts, idempotent spot escrow bridge, live Binance spot-index mark with mock
    fallback, 1,800-sample rolling settlement window, close-only/expiry phase driver and
    mark-price liquidation proposals. No funding worker/state.
  - **BFF (`order_system/`):** added `Product::Delivery`, `delivery_flow.rs`, `delivery_api.rs`,
    inverse base-coin holds/margin/fee economics, contract-status and mark health/price-band gates,
    shared order/conditional/state/wallet routes (base-coin delivery bridge transfers) and native
    `/delivery/v1/{contracts,mark/{symbol},positions,account,orders,settlements}` reads.
  - **Terminal (`trading_terminal/`):** added the Delivery tab with date-qualified contract
    selector (`BTCUSD_QUARTER · 2026-12-25`), contract/expiry strip, inverse contract ticket,
    positions/orders, Delivery wallet account and spot↔delivery collateral transfers; refined the
    responsive header so tabs and selector remain separate.
  - **Control plane (`k8s_control_plane/`):** added `DeliveryLedgerService`
    (`delivery-ledgerservices.matching.io`; catalog now 17 control-plane kinds / 18 CRD manifests)
    with validation, CRD/store/API wiring (`/api/v1/delivery-ledger-services` CRUD, manifests,
    pause/resume, upgrade/rollback, console proxy), operator status/rollout and rendered ledger
    StatefulSet/Services/PDB/NetworkPolicy/contracts ConfigMap, plus per-cell worker-supervisor
    ConfigMap/Deployment and console/mark Services. `OrderSystem` delivery targets carry ledger/mark
    addresses and contract terms. Billboard skips delivery symbols from the spot projection until a
    delivery `LiveContract` exists.
  - **Quickstart:** converted the raw delivery manifests into two `DeliveryLedgerService` CRs
    (`delivery-btc`, `delivery-eth`), wired the packed `quick-delivery` supervisor shard,
    `OrderSystem` delivery targets, `MarketDataService` delivery feed groups/mark sources, additive
    bridge/engine/market-data NetworkPolicies, BTC seed and `matchengine-delivery-ledger` image to
    the kustomize overlay/script. Live `match-quickstart` migration installed the CRD/RBAC, rolled
    the control plane to the new image, adopted the existing `delivery-btc`/`delivery-eth` PVCs and
    ledger state, split the shared worker pod into per-cell supervisors, and repointed BFF/market
    data at the per-cell mark Services while preserving live positions.
  - **Docs/artifacts:** copied the standalone architecture diagram to
    `docs/delivery-futures.html`, exported `docs/delivery-futures.png` (5238×2754) and linked it
    from both READMEs and the delivery docs index; updated EN/CN READMEs, `delivery_ledger/`,
    `order_system/`, `trading_terminal/`, `market_data_system/`, `match_engine/`, `ledger/`,
    `shared/`, control-plane docs, `AGENTS.md`, `TODO.md` and `PROJECT_STRUCTURE.md` for V1.
  - **Checks:** `delivery_ledger` fmt/clippy/tests pass; `k8s_control_plane` fmt, clippy
    (`--all-targets --locked -D warnings`) and full tests pass (434 lib + 9 CLI + integration
    quickstart/backup suites); kustomize quickstart render succeeds; `scripts/check-docs.py`,
    `scripts/check-pins.py` and `git diff --check` pass. Live OrbStack verification: 17/17 CRD
    watches healthy, validation 0 errors, delivery cells Ready, per-cell worker supervisors
    running, BFF `/delivery/v1/contracts|mark|account|positions` healthy and existing positions
    preserved.

- **2026-12-21 — Delivery futures Phase 1 ledger core (`delivery_ledger/`).**
  - **New crate:** `matchengine-delivery-ledger` with its own OpenRaft type config, wire **v1** /
    snapshot **v1** (`MRDLVSNAP`, codec `delivery-ledger`), gRPC API/client/network plumbing,
    bootstrap ConfigMap loader, status/console listener and `delivery-ledger`/`delivery-cli`
    binaries. Added the `matchengine.delivery.raft.v1` proto package to `shared/ledger-kit`.
  - **Inverse math:** new `delivery_ledger/src/math.rs` implements checked base-coin notional,
    tiered IM/MM with tax-bracket maintenance amount, harmonic entry price, signed inverse PnL,
    base-coin fees rounded up to base precision, liquidation/bankruptcy prices (including the
    no-price-liquidation short sentinel) and settlement PnL/fees with golden tests.
  - **State and lifecycle:** adapted perp state for delivery with base-coin collateral, no funding
    state/commands, contract status gates (`Listed`/`Trading`/`CloseOnly`/`ExpiryHalt`/`Settling`/
    `Settled`/`Delisted`), engine-zero-fee ledger-computed base fees, inverse margin/PnL/entry,
    liquidation/ADL/backstop math, bridge transfers/insurance and contract risk views.
  - **Settlement:** added immutable `DeliverySettlement`, `DeliverySettlementRecord`, paged
    `SettleDeliveryBatch` with deterministic user cursor, idempotent retry and conflicting
    price/epoch rejection, margin release, insurance draw/recorded shortfall with no negative user
    balance, and canonical/snapshot round-trip plus wire/snapshot tests.
  - **Docs/CI:** added `delivery_ledger/README.md`, delivery docs status updates, README/README_CN
    status and badges, `PROJECT_STRUCTURE.md`, `AGENTS.md`, CI format/clippy/test/MSRV steps and
    `check-docs.py` delivery wire/snapshot checks. Later phases (engine/BFF/workers/control-plane)
    remain planned.
  - **Checks:** `delivery_ledger` and `shared` fmt/clippy/tests pass (31 lib tests + 1 binary
    snapshot test + shared suites), Rust 1.89 checks pass, `scripts/check-docs.py`,
    `scripts/check-pins.py` and `git diff --check` pass.

- **2026-12-21 — #61 P2 control-plane/operator console follow-ups (#61j–#61o, OPS-10–OPS-15 complete).**
  - **#61j (OPS-11) error contract and scoped validation:** `request_context` now wraps every non-JSON
    manager API error (malformed JSON, wrong Content-Type, query/path extractor rejections, 404/405)
    in the shared `ErrorBody` envelope with `error`, `message`, `requestId` and `issues`; explicit
    `not_found`/`method_not_allowed` fallbacks and cross-origin errors use the same shape.
    `create_empty_shard` validates the candidate and reports only new issues versus the baseline
    catalog, so pre-existing unrelated errors do not block a safe reservation. Validation issues
    carry a best-effort `field` path and the GUI renders expandable field-level issue details.
  - **#61k (OPS-12) live refresh and routing:** the 2 s live tick now refreshes options ledger
    services; order systems without an Ingress show the quickstart order-desk front-door hint
    (`:18081/demo/` on loopback, `orders.<domain>` for console hosts).
  - **#61l (OPS-13) list scaling and search:** every list endpoint accepts `q`, `phase`, `state`,
    `family`, `expiry`, `group`, `limit`, `offset`, `page`/`pageSize` and returns `total`,
    `hasMore`, `nextOffset` and `groups`; `/api/v1/symbols` classifies state/family, and the new
    `/api/v1/option-ledger-services/{name}/contracts` endpoint searches/filters/groups contracts by
    expiry with paging. The options GUI adds a server-backed contract explorer, renders
    chain/conditions and expiry metadata, removes the bogus spot-ledger discovery line, skips
    whole-table rerenders via HTML signatures, and adds a global search palette backed by
    `/api/v1/search` (`⌘K`/`Ctrl+K`).
  - **#61m (OPS-14) readiness and observability:** `/api/v1/health` reports component status for
    validation, Kubernetes API reachability, all 16 CRD watches, the operator Lease holder/renew
    heartbeat/last successful reconcile (annotated on the Lease by the operator) and published
    backup freshness; `/api/v1/ready` returns 200/503 from the same snapshot and manager probes use
    it. Added the `quickstart-operator-metrics` Service plus `/api/v1/operator/metrics` proxy and
    health links, pod log view `/api/v1/logs`, and a clickable GUI health modal, validation drawer,
    status/conditions card with `observedGeneration`, and per-process pod-log buttons. Operator
    Prometheus metrics now include last reconcile/success/failure timestamps and last duration.
  - **#61n (OPS-15) concurrency and idempotency:** mutation middleware records every manager API
    mutation as an operation resource (`/api/v1/operations`, `/{id}`, `/{id}/events` SSE),
    enforces `Idempotency-Key` replay/conflict semantics (including concurrent duplicate
    serialization), and honors `If-Match`, `X-Resource-Version` and `?resourceVersion=`
    preconditions with `409 resource_version_conflict`; detail responses include `resourceVersion`.
    CRD persistence compensates already-applied changes in reverse order on failure, and
    Kubernetes API errors map 400/401/403/404/409/422 to typed manager errors (409
    `kubernetes_conflict`, 422 `kubernetes_invalid` with an issue) instead of a blanket 503.
    Tests cover idempotent replay/conflict, operation/SSE, stale and concurrent preconditioned
    mutations, and exclusive operator Lease contention until expiry.
  - **#61o (OPS-10) lifecycle completeness:** added validated, audited `PUT`/`DELETE` endpoints for
    shards, market-data services, order systems, spot ledgers, perp ledgers and trading terminals
    (with typed delete confirmation and ledger reference protection; option ledger already had
    guarded `PUT`/`DELETE`). The embedded GUI adds a guarded CR JSON editor with field-level diff
    preview, optional `If-Match`, reason/approval headers and typed confirmation, plus delete
    actions and `+ new` entry points for every service family.
  - **Live `match-quickstart` rollout:** built `matchengine-k8s-control-plane:0.0.41-p2`,
    applied the updated quickstart control-plane manifest (operator metrics Service and `/ready`
    probe) and RBAC (`pods/log` + `leases` read for the manager), and rolled
    `quickstart-operator`/`quickstart-manager`. Both pods are Ready; `/api/v1/ready` returns 200,
    `/api/v1/health` reports 16/16 CRD watches ok, Kubernetes API ok, operator lease/reconcile ok,
    validation 0 errors (backup `not-configured` is non-fatal because quickstart has no backup
    Job), `/api/v1/operator/metrics` proxies operator metrics, `/api/v1/logs` returns manager pod
    logs, global search/contracts endpoints return live data, and unknown API routes return the
    JSON error envelope with `requestId`.
  - **Checks:** `k8s_control_plane` fmt, clippy and full tests (unit + integration), Rust 1.89
    checks, kustomize renders for all four targets, `scripts/check-docs.py`, `scripts/check-pins.py`
    and `git diff --check` pass.

- **2026-12-21 — Router skipped-event fixes and close-only operator reporting.**
  - **Perp router cursor ordering:** `perp_ledger/src/ingest.rs::router_commands` now advances each
    non-empty `ApplyPerpPostings` only to its last posting's event id and sends a final empty
    `ApplyPerpPostings` at the page boundary. A same-cell `ApplyPerpEvents` later in the same batch
    can no longer see its fill as out-of-order and silently skip it (the skipped fill left a stale
    reduce-only order holding margin and caused repeated `400 invalid_order`). Regression tests
    cover same-cell `[Rested, Fill]`, `[Amended, Fill]`, and cross-cell postings with same-cell
    fills in both orders.
  - **Spot router regression:** added a test for two same-page amends
    (`1174600 -> 1174618 -> 1174650`) followed by a fill, confirming the per-page amended-sequence
    override keeps the fill routed without moving the target close-only.
  - **Operator visibility:** `LedgerService.status` now reads `ledger_targets_close_only`; a
    non-zero count degrades the service and adds a `TargetsOpen=False`/`CloseOnlyTargets` condition
    with the explicit `ledger-cli open-target`/console reopen hint so a latched target is not left
    silently down after a router rollout.
  - **Live state checked and rolled out:** `quick-spot-ledger-0` reported
    `ledger_targets_close_only 0`, and the previously stuck perp order
    `7721601332192684802058` is `Cancelled` with `cancel=Done`. Built
    `matchengine-perp-ledger:0.0.41-routerfix` and
    `matchengine-k8s-control-plane:0.0.41-closeonly`; rolled `quick-perp-router`,
    `quickstart-operator` and `quickstart-manager`; all pods ready, operator
    reconciled with `action_failures=0`, both `LedgerService`s report
    `TargetsOpen=True (0 targets close-only)`, validation has 0 errors, and the
    terminal/console/BFF/options-chain endpoints return 200.
  - **Checks:** `ledger`, `perp_ledger` and `k8s_control_plane` fmt, clippy and full tests pass,
    including Rust 1.89 checks; `scripts/check-docs.py`, `scripts/check-pins.py` and
    `git diff --check` pass.

- **2026-12-21 — #62f worker reconnect and ledger-roll resilience (complete).**
  - **Shared gRPC endpoint profile:** added `matchengine-ledger-kit::grpc_client::GrpcClientProfile`
    (5 s request timeout, 2 s connect timeout, HTTP/2 keepalive every 5 s with a 3 s timeout while
    idle, TCP keepalive 30 s / 10 s / 3 retries, `TCP_NODELAY`) and applied it to the spot, perp and
    options ledger clients, every ledger/perp/options dispatcher/ingestor engine client, the
    `ledger-cli` engine read, the order-BFF `EngineGrpcClient`, and the engine follower-read gRPC
    linearizer. Half-open HTTP/2 connections are now detected instead of pinning a worker/BFF to a
    replaced pod.
  - **Leader/channel recovery:** the BFF engine client and engine linearizer evict cached channels
    on transport failures/timeouts before rediscovering the leader; the spot `LedgerClient` now
    treats `DeadlineExceeded`/`Cancelled`/`Unknown` like `Unavailable` on the cached-leader path so
    a timed-out old leader falls back to the seed Service instead of failing the write. Existing
    perp/options `with_leader` redirect/retry loops now run over keepalive channels.
  - **Router replay hardening:** spot and perp routers now remember an amended
    order's new engine sequence for the rest of the page (and ignore unbound
    `Amended` events like the ledger state machine) so a fill against the amended
    sequence in the same page cannot move the target close-only during replay.
  - **Worker backoff and warning throttling:** added `matchengine-service::retry::{Backoff,
    FailureLog}` (bounded exponential delays plus first-warning / interval / suppressed-count /
    recovery notices). Applied to spot/perp/options dispatchers and routers, spot/perp/options
    ingestors, `perp-mark` (risk/trigger/checkpoint/NATS), `perp-funding`, `perp-liquidator`,
    `options-pricer` checkpoint submissions, `options-expiry` failure classes, the shared bridge
    worker, the spot retention monitor and the BFF options private feed. Transient connection
    failures now log one warning per 30 s window with `attempts`/`elapsed_ms`/`suppressed` and one
    recovery line instead of one line per failed poll.
  - **Old perp voter investigation:** the old single-voter perp pod could be stale yet `Running`/
    unready while its readiness/startup probe timed out (live events showed repeated
    `Readiness probe failed ... context deadline exceeded`). `rollout_perp_ledger_services` and
    `rollout_option_ledger_services` required all replicas `Ready` before replacing a stale pod,
    and `pod_needs_recovery` only classified `OOMKilled`/`CrashLoopBackOff`/`Error`/`Failed`, so the
    operator waited until kubelet escalated the pod into crash backoff before replacing it. Added
    `stale_unready_voter_for_rollout`: an unready stale voter is recreated when the remaining ready
    voters still form a quorum (or the cell is single-voter and has no other recovery path) and no
    target-revision replacement is still unready.
  - **Tests:** shared `retry` and `grpc_client` unit tests; `ledger/tests/client_redirect.rs::
    a_dead_cached_leader_reconnects_after_restart`; `order_system/src/engine_grpc.rs::
    grpc_client_evicts_a_dead_channel_and_reconnects`; `k8s_control_plane/src/operator.rs::
    stale_unready_voter_is_replaced_only_when_quorum_safe`; perp router
    `amended_sequence_can_be_filled_later_in_the_same_page`. Full `shared`, `ledger`, `perp_ledger`,
    `options_ledger`, `order_system`, `k8s_control_plane`, `match_engine --lib` tests and clippy pass.
  - **Live `match-quickstart`:** rolled the order BFF onto the `0.0.41-roll` overlay (3/3 pods
    ready, `/ready` true with 150 targets, terminal bundle 200, no BFF warnings/errors or stale
    backend state). Restarted spot router target 1; it replayed the amended-order page, recovered
    target 1 from close-only and settled probe order
    `35388949743979055771827680035907848051` as `FILLED` with spot outbox pending 0. Rolled the
    options worker supervisor and pricer deployments: both replacement pods became ready, the
    options ledger kept its leader and drained pending outbox back to 0, the chain stayed at
    146/146 marked (20 trading), the overview sequence advanced from 6,774,903 to 6,777,301 and
    the pricer returned to `ready`/`healthy` with 146 marks. Spot, perp and options ledgers all
    reported pending outbox 0 and a leader; no dropped settlements or stale terminal/BFF state
    were observed. The updated ledger/perp/options overlay images were not rolled because local
    Docker builds exhausted host memory and triggered probe timeouts; their fixes are covered by
    the tests above, and the live spot router is left at `--page-limit 100` until a fixed ledger
    image can be deployed.

- **2026-12-21 — Options target close-only recovery and terminal local-time display.**
  - **Options close-only root cause:** target 19's ingestor page at cursor
    `EventId { log_index: 50002, ordinal: 0 }` contained fill `52479` vs maker `52478` (log
    `50004`) while the dispatcher binds for `52478`/`52479` landed at ledger seq
    `5967235`/`5967236`, just after target 19 was moved close-only at seq `5967127` by the old
    5 s unbound-sequence grace during a worker restart. The ledger therefore missed the fill and
    kept stale open orders/positions for users 2 and 3 on contract 19 (the engine had already
    closed them); the BFF projected `CLOSE_ONLY` for the target and terminal row selection cleared
    the ticket instead of seeding a reduce-only close. Recovering with the old worker also exposed
    the same race on target 2 (cursor `14819:1`, fill `15665`/`15666` at log `14820`).
  - **Options ingestor fix:** `options-ingestor` now has `--unknown-sequence-grace-ms` (default
    30 s, `0..=60000`) with exponential retry up to 250 ms before writing the close-only gate, and
    a halted ingestor polls the replicated target status and resumes automatically after an
    operator `open-target` clears the gate without a pod restart (replaying from the persisted
    cursor). `options_pipeline.rs` now covers the open-target resume path; `options_ledger` fmt,
    clippy and full tests pass.
  - **Terminal close-only fix:** `optionReduceOnlySeed` seeds a reduce-only opposite-side ticket
    when a close-only/expiry-halt position row or reducing chain click is selected; the `Close`
    button path remains the same. `trading_terminal` tests cover the helper.
  - **Terminal local time:** replaced the UTC formatters in `lib/time.ts` with local-time
    formatters and updated trades, order/fill history, wallet, notifications, options transfers
    and chain-snapshot copy (headers are now `Time`, not `Time (UTC)`). `Chart` and `OptionsChart`
    shift epoch seconds by the browser's local UTC offset before passing them to
    lightweight-charts and supply local `tickMarkFormatter`/`timeFormatter`, so historical
    `/md/klines` bars, live candles, crosshair and underlying samples display local wall-clock
    time with local day boundaries like Binance; option contract expiry dates remain UTC calendar
    dates because the date is part of the contract symbol. `tests/time.test.ts` covers the shift
    and formatters; `npm run check`, `npm test` and `npm run build` pass.
  - **Live `match-quickstart`:** rolled `quick-terminal` to
    `matchengine-trading-terminal:0.0.41-local1` (bundle `index-aLMRnxLS.js`); browser check showed
    the trades tape at `08:44:03` local and the `1s` chart with `HISTORY 500` at
    `08:43`/`08:43:13`/`08:43:26`/`08:43:39`/`08:44` local. Built a minimal overlay image
    `matchengine-options-ledger:0.0.41-close1` (overlaying options binaries onto the existing
    runtime image; the full bake was canceled after host memory pressure destabilized OrbStack
    probes), patched `OptionLedgerService quick-options-ledger` to it and rolled
    `quick-options-ledger-0` + `quick-options-ledger-worker-supervisor`; opened target 19 (replayed
    `50004..50013`, orders `52478`/`52479` Filled, users 2/3 contract-19 positions flat) and later
    opened target 2 (ingestor logged `resuming after target close-only was cleared`, orders
    `15665`/`15666` Filled at seq `14820`). All active targets 1–20 are open, no pending outbox,
    BFF shows contracts 2/17/19 `TRADING`; repo manifests keep image tag `0.0.41`, working tree
    only, not committed. `scripts/check-docs.py`, `scripts/check-pins.py` and `git diff --check`
    pass.

- **2026-12-20 — Ledger user-ID sharding: static two-shard spot/perp slice and live quickstart deployment.**
  - **Design/scope:** implemented the pragmatic static two-shard slice from
    [`LEDGER_USER_SHARDING_DESIGN.md`](./LEDGER_USER_SHARDING_DESIGN.md) for spot and perp.
    Replicated catalog, `ShardConfig`/`RouteStamp` fencing, migration protocol, router
    journal/posting receipts and options sharding remain open.
  - **Spot ledger:** wire v7 / snapshot v9 with a v8 snapshot loader; appended
    `LedgerCommand::ApplySpotPostings`, `PostingRole`, `LedgerOutcome::PostingsIngested` and
    `AccountOwner::Clearing`; batch validation/undo and cursor advance for cross-shard postings;
    `UserRangeSet` + `--user-range` admission guard; `RoutedLedgerClient` (`--spot-route`) for
    bridges; standalone `ledger ingestor --cell` router; console `clearing` label; cross-shard and
    wrong-shard tests.
  - **Perp ledger:** `UserRangeSet` + `--user-range` guard; router resumes mixed empty/applied
    cell cursors from the minimum cursor; `route_page` now skips unbound `Rejected` events so an
    order rejected at intake (which never receives a dispatcher binding) no longer moves targets
    close-only after the grace window; `Amended` postings keep the new engine sequence and the
    old sequence separately when the router falls back to the old binding before the dispatcher
    rebind, so applying the amendment still records the new sequence binding instead of losing
    it (which previously left a later fill unbound and moved target 1 close-only); tests for user
    ranges, cursor recovery, unbound rejections and the pre-rebind amendment path.
  - **BFF/control plane:** `order_system/src/routing.rs` shard route resolver and routed
    enforcement with order-id shard cache/scan; target config carries `ledgerShards` /
    `perpLedgerShards`. Control-plane model/render/validation gained user ranges, shard routes,
    perp `shardId`, spot/perp routers and order-system shard lists. `billboard::project` projects
    each perp market once across user-range shard CRs (previously duplicate `PerpLedgerService`
    market lists alternated `source.projectedFrom` on perp `LiveContract`s, bumping
    `metadata.generation` every reconcile and driving the operator into a self-sustaining loop at
    its 250m CPU limit, ~25% of a core; after rolling `0.0.41-shard2` the operator sits at ~1m /
    <1% CPU with 60s reconciles). Quickstart `platform.yaml` now
    declares two spot CRs (`quick-spot-ledger`, `quick-spot-ledger-1`), two perp CRs
    (`quick-perp-ledger`, `quick-perp-ledger-1`), standalone spot routers (targets 1/5) and
    `quick-perp-router`, per-CR ingestors disabled, bridge/options `spotRoutes` with pinned
    escrows, and order-system shard lists.
  - **Live `match-quickstart`:** rolled spot shard 0 (existing PVC/snapshot retained) and fresh
    spot shard 1 on `matchengine-ledger:0.0.41-shard`; perp shard 0 (retained PVC/snapshot) and
    fresh perp shard 1 on `matchengine-perp-ledger:0.0.41-shard`; spot routers
    `quick-spot-router-1`/`-5`; `quick-perp-router` (memory raised to 64Mi request/1Gi limit;
    image `matchengine-perp-ledger:0.0.41-shard3` with the unbound-rejection and amended-sequence
    fixes); options rolled
    with the spot routes and options escrow pinned to spot shard 0; `quick-orders` unpaused at 3
    replicas on `matchengine-order-system:0.0.41-shard`; operator/manager rolled to
    `matchengine-k8s-control-plane:0.0.41-shard2`. Repo manifests keep image tag `0.0.41`.
  - **Verification:** all pods Running/Ready; existing users 1/2/3 balances and orders preserved;
    wrong-shard writes rejected (`wrong_shard`); user 1000 deposits on shard 1 and the BFF reads
    them from shard 1; cross-shard spot fills on `gbpusd` (user 1000 against shard-0 liquidity)
    and `spyiusd` produced exact-opposite clearing balances on the two shards (GBP ±2.5212256,
    USD ∓2); perp cross-shard fill engine sequences 896329/896324 applied on both shards (user
    1000 position on shard 1); user 1000 spot→perp transfer complete with escrow `4294967295` on
    spot shard 0; user 1000 spot→options transfer complete, options bridge `backed: true` and
    escrow `18446744073709551615` at 2,050,010; spot routers caught up (target 1 log 1034107,
    target 5 log 48), perp router caught up with target 1 open (repaired the missed sequence
    897064 binding on shard 0 via `BindPerpOrder`, reopened target 1, then applied the previously
    blocked fill at engine sequence 896865/order 897064 and the later cancel at 896879); post-fix
    live checks placed a new cross-shard perp fill (engine sequences 897969/897970 applied on
    shards 0/1) and a resting order amend/cancel (898082→898085) with target 1 remaining open and
    no router warnings; terminal/BFF views for `gbpusd`, `spyiusd`, `btcusdt-perp`,
    `ethusdt-perp` and `qqq-680c` (contract 17) OK.
  - **Checks:** `ledger`, `perp_ledger`, `order_system`, `options_ledger` and `k8s_control_plane`
    fmt/clippy/tests pass (including updated `quickstart` tests and new billboard/router tests);
    MSRV 1.89 `cargo check --all-targets --locked` passes for `shared`, `match_engine` and
    `k8s_control_plane`; perp positions SLO bench passes; `scripts/check-docs.py`,
    `scripts/check-pins.py`, `git diff --check` and kustomize renders for `deploy`,
    `deploy/quickstart` and `overlays/lab` pass. Working tree only, not committed.

- **2026-12-20 — OrbStack quickstart CPU root cause and snapshot/probe fixes.**
  - **Root cause:** the host (24 GB) was overcommitted by the 12.3 GB OrbStack VM plus
    `OrbStack`'s GUI/main process holding ~9.2 GB of mostly swapped malloc allocations and
    spinning at ~100% CPU in SwiftUI view deallocation/notification-observer removal, while the
    guest ran 450 `matchengine-raft` processes (438 option engines across 146 contracts x 3
    replicas). Every 30 minutes all 20 engines in each main `quick-options` pod fired their
    snapshot timers together; 60 engines encoded/fsynced 3.1-4.7 MB snapshots simultaneously under
    the 2-core pod quota, stretching the storm to ~4 minutes (guest 3.5-6.8 cores, container
    throttling, Raft heartbeat timeouts, readiness-probe 503s, OOM kills and host load 15-23).
  - **Fixes:** restarted only the OrbStack GUI/main process (the VM manager, VM and Kubernetes
    stayed up; the new GUI uses ~0-1% CPU and ~146 MB RSS, freeing ~2.5 GB swap). In
    `match_engine`, `spawn_snapshot_timer` now delays the first tick by a stable hash jitter over
    `(node_id, http_addr)` so co-scheduled engines spread snapshots across the interval (unit
    test `snapshot_jitter_spreads_engines_across_the_interval`), the actix access logger excludes
    `/ready` (the supervisor probes every child every 2 s), and supervisor children default
    `MALLOC_ARENA_MAX=2` to bound glibc's per-thread arena retention. Built
    `matchengine-raft:0.0.41-snapjitter` and rolled the `quick-options-261225` SymbolShard through
    the operator one pod at a time; all 3 pods are Ready on the new image.
  - **Verification:** quick-options engine PSS dropped from 3.86 GiB to ~1.2 GiB (~19-20 MB per
    engine), guest `MemAvailable` rose from ~0.46 GB to ~4.8 GB, `/ready` access log lines dropped
    to 0, and snapshot requests are staggered (e.g. `quick-options-1` 11:08:47/11:09:47,
    `quick-options-2` 11:10:57). Guest baseline dropped to ~1.0 busy core, OrbStack Helper to
    ~75-134% CPU (from 450-800%), host load to ~2.7 and swap used to ~4.9 GB. `match_engine`
    fmt, clippy (`--lib --bin match_supervisor --bin matchengine-raft -D warnings`), lib tests
    (250 passed) and supervisor tests (8 passed) pass. Working tree only, not committed.

- **2026-12-20 — #64i terminal display/precision/Greeks/risk/copy cleanup (complete, P2).**
  - **Options Greeks & OI:** `optionFormat.greek` defaults to Binance-style per-share decimals
    (`value / multiplier`) with a persisted `Greeks: per share / ×100 contract` toggle in the
    options workspace (`OPTIONS_GREEKS_PER_CONTRACT_KEY`); chain headers/cells and ticket Greeks
    carry `greekTitle` tooltips showing both per-share and per-contract units. `numberValue`/
    `ivLabel` return `—` for blank, zero and intrinsic-fallback values instead of `n/a`/`0.00%`.
    The chain OI cell keeps the compact count and its tooltip shows exact contracts, USD notional
    from `openInterestUsd` and volume; `useOptionOpenInterestMap` now carries
    `{openInterest, openInterestUsd}`.
  - **Options margin/health:** new `optionsRisk.optionMarginDisplay` derives cash-based free
    margin from `account.available` and health `∞` for funded flat accounts with no ledger risk
    record, explains the derivation in the ticket footer, keeps the pending state for open
    positions without a checkpoint, and handles zero-maintenance risk records. Ticket free
    margin/health/note use it (exact tooltip on free margin); `OptionMarginPanel` resets its
    result/error on contract/expiry/seed changes.
  - **Spot/perp ticket, debug & history:** `Ticket` `Avbl` uses `formatAmountCompact` with the
    exact ledger balance in the tooltip. `DeskHistoryPanel` renders the raw engine event stream
    only when Debug is enabled (threaded from `App` -> `OrdersPanel`). History tab tooltips
    distinguish loaded server pages from the recent live snapshot while keeping loaded/recent
    labels.
  - **Notifications/copy:** `normalizeNotificationSymbol` maps lowercase/internal ids
    (`gbpusd`, `btcusdt-perp`, `qqq-680c`); `notificationRouteLabel` renders transfer legs as
    `Spot → Options`/`Options → Spot` instead of lowercase internal names. Result banners clear
    on seed/contract/margin-seed changes via the expanded `resetKey`.
  - **Tests/live:** `trading_terminal` `npm run check`, `npm test` and `npm run build` pass (new
    optionFormat/optionsRisk/notifications cases). Rolled `quick-terminal` to
    `matchengine-trading-terminal:0.0.41-g64i` (bundle `index-BXnK8jB-.js`). Live browser checks
    verified the QQQ/USD chain (146 contracts), Greeks toggle (`1.0000` ↔ `100.00` with both-unit
    tooltip), funded-account `Free margin 100,000.00` / `Health ∞` / footer explanation, OI
    tooltip (`OI 2 contracts · $135.85K USD · Vol 90`), `0 recent` history count, spot GBP/USD
    view with compact `Avbl 999,987.108682 USD` and exact tooltip `999,987.108682998191487808 USD`,
    and the raw debug stream hidden with Debug off and shown with Debug on; perp state API returns
    200. Working tree only, not committed.

- **2026-12-18 — #64l perp resting-order freeze/IM economics projection (complete, P2).**
  - **Ledger-authoritative economics:** added `estimate_perp_ledger_economics` in
    `order_system/src/freeze.rs` (normal resting perp orders use maker economics at the order's
    leverage; reduce-only orders post no initial margin, so their freeze is the estimated fee
    reserve only with `initial_margin = 0`). `EngineBackend::enrich_perp_economics` in
    `order_system/src/state.rs` resolves each resting/parked perp engine order by sequence from the
    perp ledger (`OrderView` leverage + `reduce_only`) with bounded concurrency (8), rebuilding
    `DeskOrder.economics` and `leverage` before `freeze_state` and in the full-book response. In
    ledger-only mode it retries sequences still missing from the ledger for up to 4 attempts x
    15 ms to cover the engine-book-before-`BindPerpOrder` race; the in-memory leverage map remains
    the fallback for inline targets, and ledger-mode placement now remembers its fallback leverage
    too.
  - **UI:** the terminal perp Open Orders **Freeze** column now renders the projected USDT
    freeze/IM amount, with a cell tooltip breaking down leverage/position, notional, IM/fee,
    maker basis and reference price (`OrdersPanel.tsx`).
  - **Tests:** `freeze::tests::perpetual_ledger_reduce_only_freezes_only_the_estimated_fee` covers
    normal and reduce-only economics; `perp_order_entry_test::bff_serves_a_perp_target_and_binds_the_perp_intent`
    asserts the resting order's `/api/v1/state` economics fields, JSON shape, aggregate freeze
    count/sum and the out-of-process dispatcher bind path (plus an economics assertion in the
    cache-freshness out-of-process bind test). `order_system` fmt, clippy (`-D warnings`) and full
    tests (176 passed, 2 ignored + drain 1 passed) and `trading_terminal` `npm run check`/
    `npm test`/`npm run build` pass.
  - **Live OrbStack quickstart:** rolled `quick-orders` through the `OrderSystem` CR to
    `matchengine-order-system:0.0.41-g64l2` (3/3 shard replicas Ready) and `quick-terminal` to
    `matchengine-trading-terminal:0.0.41-g64k5` (bundle `index-3PH5wYTC.js`). Live
    `/api/v1/state?target=btcusdt-perp&user_id=1` on the fresh BFF pod returned all 9 resting
    orders with non-null perpetual economics (e.g. `leverage:1`, `notional`/`initial_margin` =
    freeze, `fee_rate:0`, `basis:perpetual_margin_plus_fee`), aggregate `freeze.estimated == 9`,
    `freeze.unestimated == 0` and the aggregate USDT sum matching the per-order total. Browser CDP
    checks at 1440x900 confirmed perp Open Orders Freeze cells show USDT amounts instead of `—`
    and carry the leverage/notional/IM/fee tooltip; 0 failures.

- **2026-12-18 — #64k push-first wallet cadence, live transfer status and on-demand options margin (complete, P2).**
  - **Wallet push + adaptive polling:** `useWallet` now reuses `usePrivateFeed` on its perp target
    instead of a 3 s REST loop. `usePrivateFeed` applies the connect `SNAPSHOT` assets and AssetHub
    `assets` frames (including shared `spot_balances`), while `ACCOUNT_UPDATE` frames patch perp
    positions, mark and account risk via `patchDeskAccountState`. Perp state is seeded once and
    re-read only on reconnect/visibility/manual refresh/pending-transfer completion or a slow
    disconnected fallback; options collateral and merged transfers reconcile on initial paint,
    visibility, manual refresh and 30 s idle. While any bridge leg is pending, the merged transfer
    history polls at 1 s and refreshes the affected perp/spot/options assets on the terminal
    transition. Wallet idle 9 s now makes zero `/api/v1/assets`, `/api/v1/wallet/transfers` or
    depth-1 `/api/v1/state` requests while one private socket stays connected.
  - **Accurate live transfer status:** intermediate bridge states (`spot_source_applied`,
    `spot_destination_applied`, `perp_applied`, `options_applied`) stay **Pending** until the
    ledger's terminal `complete`/`failed`; added `isPendingTransferState`, `hasPendingTransfers` and
    `transferNeedsAssetRefresh`. The Wallet top notice now updates through Pending→Completed/Failed,
    and the perp/spot cards and source labels refresh as soon as the bridge completes. Options
    `useOptionsPortfolio` reconciles pending transfers with a 1 s authoritative overview read until
    terminal; `OptionMarginPanel` derives its result badge from the live overview transfer state,
    refreshes the spot USD source balance on completion and pulls the new pending transfer into the
    overview immediately after submit.
  - **On-demand options margin:** removed the 4 s background quote refresh and the 5 s spot USD
    assets poll. OptionTicket quotes on input changes or the new manual **Refresh quote** button;
    passive live ask/bid seed ticks keep the existing quote instead of re-quoting every tick, while
    submit compares quote metadata and proactively re-quotes when the displayed price moved, then
    keeps the existing one-retry stale-risk path. Spot USD for Add margin is fetched on demand when
    the panel opens/switches to deposit and on completion/visibility (page-level on mount/visibility
    after 15 s).
  - **Tests:** `trading_terminal` `npm run check`, `npm test`, `npm run build` pass. Updated
    `tests/transfers.test.ts` for intermediate states staying Pending and pending→terminal asset
    refresh detection.
  - **Live OrbStack quickstart:** rolled the rebuilt terminal bundle (`index-CeogK7Yt.js`) to
    `quick-terminal` as `matchengine-trading-terminal:0.0.41-g64k4` and ran headless-Chrome CDP
    checks: options idle 9 s had zero `/api/v1/assets`, zero `/options/v1/overview` and zero
    background `/options/v1/margin/quote` requests (manual **Refresh quote** sent exactly one);
    wallet idle 9 s had zero `/api/v1/assets`, zero `/api/v1/wallet/transfers` and zero depth-1
    `/api/v1/state` requests with one private socket; a spot→perp 1 USDT deposit and the reverse
    withdrawal updated the top notice Pending→Completed, refreshed perp/spot cards and source label
    within the 1 s pending cadence; an options Add margin 1 USD withdrawal and deposit changed the
    result badge Pending→Completed, updated Options Available live and refreshed spot available
    1,000,000.00→1,000,001.00→1,000,000.00. User 4 demo balances were restored (spot 1,000,000
    USD / perp 4,999.982705 USDT / options 49,989.7465 USD).

- **2026-12-18 — #64j session persistence, multi-tab inactive state, build-update notice and query-string hygiene (complete, P2).**
  - **Session persistence:** added safe `localStorage` helpers (`src/lib/persistence.ts`) for the
    trading user id, last view, selected spot/perp market, chart interval, order-book precision and
    Total mode, trade-tape side/min-qty filters, wallet direction/route/date filters and options
    Around-ATM window/strike min/max filters. `src/lib/session.ts` canonicalizes `?view=` and strips
    `underlying`, `expiry`, `contract` and `tab` when leaving Options; an explicit `?view=` wins
    over the `/options` pathname. User-id writes sync across open tabs via the `storage` event.
    Options deep links only widen persisted filters when the linked contract would actually be
    hidden by them, so reloads keep the trader's filters.
  - **Build-update notice:** `watchForNewBuild` no longer calls `location.reload()` silently; it
    reports each new hashed entry once. `App` shows an explicit banner (“A new terminal build is
    available.”) with **Reload** and **Later** buttons; Reload refreshes the bundle while the
    persisted user, symbol, view and filters survive.
  - **Multi-tab inactive state + takeover:** `LiveTabProvider` exposes `{ live, takeOver }` via
    `useLiveTabControl`. Every view (spot, perp, wallet, options) now renders a standing-by
    `TerminalInactive` panel — “Terminal is live in another tab.” — with the persisted user id and a
    **Use here** takeover button instead of an empty placeholder ticket/workspace, trade bar or
    misleading “order desk connected” footer; the banner and card use the existing shell/panel styles
    with 44 px mobile actions.
  - **Tests:** `trading_terminal` `npm run check`, `npm test` and `npm run build` pass. Rewrote
    `tests/build.test.ts` for notice-once/no-auto-reload behavior, expanded `tests/session.test.ts`
    for query stripping and initial-view precedence, and added `tests/persistence.test.ts` for
    user/symbol/view/filter round-trips, malformed values and blocked storage.
  - **Live OrbStack quickstart:** rolled the rebuilt terminal bundle (`index-CehUMhdA.js`) to
    `quick-terminal` as `matchengine-trading-terminal:0.0.41-g64j2` and ran headless-Chrome CDP
    checks at 1440×900: user 4/perp/1m/quote-total/BUY/0.01-qty survived reload, plain `/` restored
    persisted view and user, options→wallet and options→spot stripped `underlying`/`expiry`/
    `contract`/`tab` while preserving `debug=1`, options window/min/max persisted across reload,
    build-check override showed Reload/Later with no silent reload and Reload preserved the session,
    and all four follower views showed the inactive notice with user 4 and no placeholder workspace
    with **Use here** takeover rendering the real workspace. All assertions passed (0 failures);
    user 4 remained flat with no orders.

- **2026-12-18 — #64h responsive/mobile layout, compact chain and desktop panel fit (complete, P2).**
  - **Desktop 1440 fit:** fixed-layout compact asset tables (including the perp transfer
    table) and wallet all-account/position tables now stay inside the 250/350 px side
    columns; the order-book header wraps its precision/total/live controls instead of
    clipping, and the precision label relies on the select's aria-label. Assets, book,
    wallet and options panels have no horizontal panel overflow at 1440×900.
  - **Mobile shell and trades:** at `<= 767px` the terminal is a `100dvh` shell with
    internally scrolling views, hidden desktop footer and 44×44 px touch targets. The header
    keeps a compact last-price/Bid/Ask/Spread BBO line. Spot and perp tickets move into a
    bottom sheet with a 44 px close button, opened from an in-flow sticky Trade bar; the
    sheet contains the wallet strip and ticket, closes on backdrop/close/escape, and order
    tables scroll horizontally with untruncated seq/side/price cells (57 px action rows).
  - **Mobile options:** the chain renders a five-column compact grid (Call Bid | Call Ask |
    centered Strike | Put Bid | Put Ask) with 46 px rows, a mobile column header and no
    horizontal chain scroll; virtualized row height adapts to 46 px. The options bottom tabs
    wrap into two 44 px rows instead of a 550 px rail; Export sits in its own action row.
    The Trade bar is an in-flow layout row below the scroll region, and the ticket sheet has
    a 44 px close button, so the bar never overlaps Exercise history/Transactions at any
    scroll position. Expiry tabs and filters wrap safely at 390 px with 44 px controls.
  - **Deeper book levels:** terminal book views (spot/perp and options) now request/render
    `DEPTH_ROWS = 20` per side, and the engine market-data snapshot default (`--market-data-depth`
    and `MarketDataConfig::default`) is raised from 10 to 20 levels per side. Added a
    `DepthBook.view(20)` unit test; the quickstart liquidity simulator currently rests 5
    levels/side, so the live lab renders those available levels.
  - **Tests and live checks:** `trading_terminal` `npm run check`, `npm test` (added the
    20-level depth view test) and `npm run build` pass; `match_engine` fmt, clippy and full
    tests pass (with `MATCHENGINE_TEST_TIMEOUT_SCALE=2`). Rolled the rebuilt terminal bundle to the
    `match-quickstart` `quick-terminal` deployment and ran headless-Chrome CDP
    viewport/no-overlap assertions at 1440×900 and 390×844: zero page horizontal overflow,
    spot/perp/options panels fit, mobile BBO visible, Trade button 120×44, ticket sheets open
    inside the viewport with 44×44 close controls, compact chain 380 px wide with all five
    columns/46 px rows and centered strike, bottom tabs within 380 px, mobile Trade bar below
    the scroll region with zero tab overlap at the page bottom, and all visible buttons/
    selects/inputs ≥44 px. User 4 remained flat with no orders after the #64g/#64h checks.

- **2026-12-18 — #64g options chain/ticket first-use, All-expiry and reduce-only UX (complete, P2).**
  - **Initial selection and seeding:** first load now defers automatic contract selection until
    a positive live underlying mark exists (`nearestOptionRow` returns null on `<= 0`) and then
    selects the nearest ATM call; explicit deep links and user row clicks still resolve
    immediately. `OptionTicket` treats empty/zero/negative prices as unset, seeds from the first
    positive ask (Buy) or bid (Sell) with mark/last fallback, follows live ask/mark/BFF fallback
    updates while the price is untouched, and makes the price sticky on typing or Bid/Mark/Ask
    clicks (`optionSeedPrice`/`firstPositivePrice`/`positivePrice`). Cryptic `Limit price 0`
    first paint and off-ATM defaults are gone; `optionCloseSeed` no longer returns a zero price.
  - **Mark freshness:** the page computes one header freshness and passes `markStale` to the
    ticket (`resolveMarkStale`); the ticket no longer derives a contradictory `Mark is stale`
    banner from row/fallback timestamps while the header says `mark live`.
  - **All-expiry Around-ATM:** extracted `groupOptionChainStrikes`, `filterOptionChainStrikes` and
    `optionChainAtmKeys`. The ±N window is applied independently per expiry in the All view, so
    every expiry is reachable and each expiry keeps its own ATM badge; focused expiry behavior is
    unchanged.
  - **Reduce-only close UX:** `reduceOnlyPositionState` validates an opposite-side open position
    and closable volume before quoting; flat/wrong-side/over-sized closes block locally with
    neutral copy instead of issuing a 400, and the 4 s background quote refresh stops/clears once
    the position closes. Reduce-only quotes hide opening-short IM/MM/leverage, show **No new
    margin**, and cap Max contracts by the closable position. Clearing quote, seed note
    and ticket state no longer polls after a close fill.
  - **Stale banners:** ticket result/seed note clear on new seed nonces and on contract, expiry,
    underlying or selection changes (`resetKey`), and closing seed copy clears when the position
    disappears.
  - **Tests:** terminal `npm run check`, `npm test` (added pure coverage for positive seeding,
    deferred/ATM selection, reduce-only position/volume availability, header-provided staleness,
    per-expiry All window/ATM keys and focused-expiry windowing) and `npm run build` pass.
  - **Live OrbStack quickstart:** rolled the rebuilt terminal bundle to `quick-terminal`. Fresh
    `/?view=options` first showed the waiting-for-mark prompt while the header chip was
    unavailable, then on `mark live` (underlying 661.72) selected `QQQ-261218-660-C` (660 ATM
    row, `atm selected`), seeded price `4.44` and followed the live ask to `4.39` with no stale
    contradiction. `All` showed `63 strikes`; scrolling covered `12-18`, `12-21`, `12-22` and
    `12-25`, with per-expiry ATM badges. User 4 bought 1 `QQQ-261218-660-C` and clicked Close:
    the reduce-only quote showed `Margin No new margin`, `Required hold 0.13 USD`, `Max contracts
    1` and no Initial margin/Maintenance/Effective leverage; after the filled close the ticket
    showed `No open position to reduce — uncheck Reduce-only to open a new position.`, quote and
    seed note cleared, and 5.5 s after the close there were zero additional
    `/options/v1/margin/quote` requests and zero HTTP >= 400 responses. Switching to the All
    expiry cleared the fill result banner/seed copy. User 4 ended flat with no open orders.

- **2026-12-18 — TODO.md history consolidated into HISTORY (docs only).** Removed the remaining
  completed-work prose and trailing History pointer from [`TODO.md`](../TODO.md); TODO is now a
  forward-looking roadmap (baseline, postponed/deferred decisions, open ranked queue and breakdown,
  caveats, forward OrbStack passes). Earlier HISTORY entries already record the completed
  #47–#58, #60–#64, #61b–#61i, #62a–#62e, #63a–#63m and #7a/#8/#57 slices. Previously TODO-only
  partial/immediate-state notes moved here: **#61j (OPS-11)** shared `ErrorBody`/`ApiError` carries
  `requestId` and `issues` and validation failures use `validation_failed`; **#61k (OPS-12)**
  `marketdata-live`/`marketdata-plan` hash/query deep links and the quickstart terminal fallback
  link are implemented; **#62g** Prometheus alerts and component metrics cover bridge,
  market-data, operator, ledgers, archives and line growth, pricer/ingestor/options workers expose
  counters, and the #61e live-symbol UI is live.

- **2026-12-18 — #57 options-ledger 100k/1M-position acceptance (complete, P2).**
  Added `options_ledger/benches/positions.rs` plus a `bench-support` feature and benchmark helper
  hooks (`write_benchmark_snapshot`, apply state-lock-wait samples) to build a deterministic
  128-contract fixture with 100k/1M open positions (50% long/short) and 54,001/504,001 accounts.
  Measured on the Apple M4 release bench host: at 100k positions snapshot
  encode+write 26.6 ms / 6.2 MiB, restore/rebuild/validate 40.7 ms, state-machine snapshot 22.8 ms
  (<1 µs Arc clone, 11 ms encode, 9 ms write), overlapping COW apply 2.59 ms, `PlaceOptionIntent`
  p99 3.8 µs uncontended / 42.2 µs under 4-reader contention, apply lock-wait p99 32 µs,
  `positions_by_contract(128)` p99 5.75 µs, `contract_risk` p99 125 ns, full 128-contract risk
  sweep 25.7 ms; at 1M positions snapshot encode+write 206.9 ms / 61.1 MiB, restore/rebuild/validate
  829.2 ms, state-machine snapshot 213.4 ms (<1 µs Arc clone, 175 ms encode, 34 ms write),
  overlapping COW apply 151.6 ms (88–152 ms across runs), `PlaceOptionIntent` p99 3.9 µs
  uncontended / 35.7 µs contested, lock-wait p99 28 µs, `positions_by_contract(128)` p99 9.92 µs,
  `contract_risk` p99 125 ns, full sweep 313.9 ms across 1M positions / 500k short health reads.
  Live OrbStack 146-contract checks: fresh BFF pod cold `/api/v1/backends` 49.7 ms vs 3.9–5.9 ms
  warm, cold `/eapi/v1/exchangeInfo` 9.0 ms vs 5.6–6.9 ms warm, cold
  `/options/v1/contract?symbol=QQQ-261218-660-C` 3.6 ms vs 2.3–2.9 ms warm; worker-supervisor
  rollout restart recovered to new pod Ready in 6.36 s, all 5 children running in 6.51 s, rollout
  complete in 6.72 s, BFF probe 43/43 OK (p99 14.1 ms). Recorded the full matrix in
  `docs/options/OPTIONS_LEDGER_ACCEPTANCE.md` and `docs/PERFORMANCE.md`; updated TODO, READMEs,
  `docs/options/README.md`, `OPTIONS_SYSTEM_SURVEY.md` and `options_ledger/README.md`. This closes
  the final options V1 evidence item.

- **2026-12-18 — Reports directory cleanup.** Removed the remaining four superseded 2026-12-17
  reports under `reports/`:
  - the exchange/maker-simulator findings report, whose three findings have all landed
    (perp partial-fill `amended_hold` remaining-hold sizing, options expired/amended cancel
    outbox and cross-ledger order lookup handling, and quickstart pricer/index-feed resilience
    plus metrics/alerts);
  - the three read-only live terminal reviews (`live-terminal-mm-trader-review`,
    `options-terminal-rereview`, `terminal-trader-experience`). Their P0/P1 findings are fixed
    by #64a–#64f and #62e, and the remaining P2/P3 residuals are already consolidated in TODO as
    #64g–#64o plus the #60s/#63n report backlogs. Removed inbound TODO report links, noted the
    review consolidation in the #64 caveat, and removed the now-empty `reports/` directory.

- **2026-12-18 — #64b pending/HALTED option contract gating and tradingStatus consistency (complete, P0).**
  - **BFF:** `OptionsEnforcement` now mirrors the ledger contract-status/cutoff and replicated
    target close-only gates in `ensure_contract_tradable`, so `/options/v1/margin/quote` and
    `/options/v1/orders` (including `/eapi/v1/order` and batch orders) reject `listed`/pending,
    `close_only` non-reduce-only, `expiry_halt`, `settling`/`settled`/`delisted`,
    post-last-trade-cutoff and replicated close-only-target requests with
    `400 options_contract_not_trading` before quoting or creating an intent; reduce-only remains
    only while the ledger accepts reduction. `/api/v1/backends` resolves each option's
    `tradingStatus` from the replicated contract spec (one bounded ledger-wide `contracts()` read
    per ledger, cached per target and shared with `/eapi/v1/exchangeInfo`, `/options/v1/contract`
    and `/options/v1/chain`), fixing the `listed`/PENDING `TRADING` mismatch; chain rows also carry
    the raw ledger `status`. Catalog reads keep a 100 ms contract-read timeout so an unreachable
    ledger never stalls `/api/v1/backends`.
  - **Terminal:** exchangeInfo/catalog/chain/ticket preserve `status`, `tradingStatus`,
    `lastTradeTs`, `settlementTs` and `cutoffTime`; `resolveOptionLifecycle`/`stricterOptionStatus`
    map `HALTED` pending contracts to a blocked `listed` lifecycle and fail closed across
    conflicting metadata surfaces. Non-trading expiry tabs stay inspectable but are badged
    (`Pending`/`CloseOnly`/`ExpiryHalt`/`Settling`), chain price cells are disabled, and selecting a
    pending/halted expiry shows a blocking lifecycle banner with the ticket controls/submit
    disabled, no seeded price and no margin-quote request; the default expiry remains the nearest
    trading series. The ticket shows the contract status/tradingStatus badges and blocks new risk
    for `listed` while keeping reduce-only available only for `close_only`/`expiry_halt`.
  - **Tests:** `order_system` E2E covers close-only and listed status agreement across
    `/options/v1/contract`, `/options/v1/chain`, `/eapi/v1/exchangeInfo` and `/api/v1/backends`,
    margin-quote rejection, and native/eapi placement rejection with no intent created; terminal
    tests cover pending lifecycle resolution, chain-row gating, stricter cross-surface status,
    catalog/chain metadata preservation and default trading expiry; the blackholed-ledger catalog
    read test remains bounded.
  - **Live verification:** rebuilt `matchengine-order-system:0.0.41` and
    `matchengine-trading-terminal:0.0.41` and rolled `quick-orders`/`quick-terminal` in
    `match-quickstart`. Live `/eapi/v1/exchangeInfo`, `/api/v1/backends`, `/options/v1/contract`
    and `/options/v1/chain` agree (126 pending contracts `HALTED`, 20 trading `TRADING`);
    `/options/v1/margin/quote` returns `400 options_contract_not_trading` for `QQQ-261218-585-C`
    and `200` for trading `QQQ-261225-600-C`. Browser check on the new terminal bundle
    (`index-DC0dXs-I.js`) shows pending tabs badged `Pending`, the 12-18 expiry banner
    “Contract is Listed / Pending (Halted) — trading has not opened; new risk is unavailable.”,
    all ticket controls disabled and zero margin-quote requests; 12-25 still quotes normally.
  - **Docs:** updated `docs/API_REFERENCE.md`, `docs/options/OPTIONS_BINANCE_API.md`,
    `docs/options/OPTIONS_TRADING_UI.md`, `order_system/README.md` and
    `trading_terminal/README.md`. Working tree only, not committed.

- **2026-12-17 — #64a order-state freshness, BFF cache coherence and terminal reconciliation (complete, P0).**
  - **BFF:** `/api/v1/state` snapshots are gated by the engine event cursor (`EventsStatus.last_event_id`), so an out-of-process dispatcher bind/cancel/amend invalidates the 1 s per-`(depth,user)` state cache and shared full-book cache; `fresh=1`/`no_cache=1` bypasses and repopulates both, and responses carry `state_version` and perp `ledger_seq`. Perp views read the ledger uncached (`user_state_now`), so ledger-only conditional/OCO cancels are visible immediately, and `invalidate_caches` clears state/book/perp caches after accepted writes. Added `perp_state_cache_follows_out_of_process_dispatcher_and_oco_cancel` alongside the spot delayed-bind/cancel/amend regression test.
  - **Terminal:** `stateFreshness` guards snapshots by both the engine event cursor and the perp ledger sequence (pre-cancel perp snapshots can no longer restore cancelled OCO legs); pure reducers (`reduceOrderReport`, `applyStateSnapshot`, `retryFreshState`, `ocoPairsToRemove`) drive `useDesk`, which keeps optimistic place/cancel/amend rows (both OCO legs until terminal), polls cancel/amend intents, and retries fresh state reads until the expected sequence/price/terminal state is present. `OrdersPanel` retains the OCO badge until both legs are terminal. New `tests/deskReconcile.test.ts` covers spot/perp place/cancel/amend, delayed-bind stale-cache rejection, OCO cancel and bounded fresh-state retries.
  - **Verification:** `trading_terminal` `npm run check`, `npm test` (all suites), `npm run build`; `order_system` fmt/clippy `--locked`/full tests (159 passed); `scripts/check-docs.py`, `scripts/check-pins.py` and `git diff --check` pass. Working tree only, not committed.

- **2026-12-17 — #64e options order/exercise history pagination, status labels and historical contract metadata (complete, P1).**
  - **BFF:** added `GET /options/v1/contracts?underlying=<code>` returning retained ledger
    contract metadata (including retired/settled contracts no longer in the live target catalog)
    for historical order/exercise labels; optional `symbol=`/`target=` scopes one contract.
    Underlying-filtered `GET /options/v1/orders` now expands its ledger contract set to all
    retained contracts for that underlying (honoring expiry/group filters) so retired contracts'
    orders remain in history. `/eapi/v1/exerciseRecord` resolves retired settlement contracts
    through their underlying's active target backend/quote asset. New
    `history_contract_scope` unit test plus contract-metadata endpoint assertions cover QQQ vs
    SPY scoping and retired-contract resolution.
  - **Terminal:** new `trading_terminal/src/lib/optionsHistory.ts` exhausts
    `/options/v1/orders?underlying=…&open=false&limit=512` pages via
    `X-Options-Next-Before`/`X-Options-Has-More` (deduping by order id, guarding stalled
    cursors, bounded at 128 pages), merges the live 50-row snapshot over loaded history newest
    first, and builds per-tab/status labels (`50 recent` before load, `Loaded 200 of 200 orders
    · recent snapshot 50`, loading/error/truncated copy). `OptionsPage` loads history lazily on
    tab open with loading/error/retry state, keeps old-contract rows instead of filtering them
    against current targets, exports every loaded row to CSV, and fetches retained metadata via
    `getOptionContracts(underlying)` for historical labels/terms (merged with position-embedded
    specs). `OptionsBottomTabs` shows the tab count and history status line (Retry on error).
    `historicalOptionContractRecord`/`historicalOptionContracts` parse retained camelCase
    metadata with an explicit `symbol` override.
  - **Tests/docs:** new `trading_terminal/tests/optionsHistory.test.ts` covers multi-page
    exhaustion, empty trailing pages, page truncation, stalled/missing cursor errors, live-over-
    history merge, labels/status copy, retained metadata labels and BFF URL/header parsing;
    `order_system` tests cover `/options/v1/contracts` and retained metadata. Updated
    `docs/API_REFERENCE.md`, `docs/options/OPTIONS_BINANCE_API.md`, `docs/options/OPTIONS_TRADING_UI.md`,
    `order_system/README.md` and `trading_terminal/README.md`.
  - **Verification:** terminal `npm run check`, `npm test` (146 passed), `npm run build`;
    `order_system` fmt/clippy `--locked`/full tests (156 passed); `scripts/check-docs.py`,
    `scripts/check-pins.py` and `git diff --check` pass. Working tree only, not committed.

- **2026-12-17 — #64f notification account scoping, coalescing, display symbols and rejection copy (complete, P1).**
  - **Scoped store:** `useNotifications.tsx` now keeps immutable notification buckets keyed by
    `(userId, account)` (`spot`, `perp`, `options`, `wallet`) via pure `notificationsForScope`/
    `unreadForScope`/`pushNotificationToStore`/`markScopeRead`/`clearScope` helpers. Switching
    user or product hides other buckets without losing them; returning shows the retained rows.
    Bell unread counts, mark-read and Clear act only on the active account bucket, the panel
    header and every row show the user/account label, and optional sound is suppressed for
    non-active scopes. `App` publishes the active scope and `Header` selects the active bucket.
  - **Coalescing:** `mergeNotification` coalesces amendments per client order id across
    sequence changes (one row with latest terms), partial fills per order (updating one row and
    upgrading it into a single fill row), ignores duplicate fills, dedupes terminal order
    events per order+kind, and advances one transfer row per transfer id. OptionTicket no
    longer emits a "submitted/filled" notification on success; the options overview watcher is
    the single source of terminal options fills/cancels/rejections, coalesced with any
    ticket-side rejection.
  - **Symbols/copy:** notification symbols resolve to display labels (`GBP/USD`,
    `BTC/USDT Perp`) or public option contract symbols instead of internal target ids/lowercase
    ids; reasonless cancels say `Order cancelled` without the perp mark-band phrase. New
    `trading_terminal/src/lib/orderReasons.ts` maps typed engine/ledger reasons
    (`FokUnfillable`, `PostOnlyWouldCross`, `StopWouldTrigger`, `GtdAlreadyExpired`,
    `AmendWouldCross`, `SelfTradePrevented`, `PegWouldCross`, `PegReferenceUnavailable`,
    `UnsupportedOrder`, `InvalidOrder`, `InsufficientCollateral`, contract/close-only, etc.) to
    specific trader copy; `deskErrors` and `Ticket.tsx` use the same mapping, and an untyped
    pending rejection no longer blames tick/step/post-only alone (mentions FOK liquidity and
    post-only crossing).
  - **Tests/docs:** `notifications.test.ts` covers coalescing/upgrades/dedupe, scoped
    retain/clear/read, account/view mapping, display symbols, transfer progression and beep
    policy; `deskErrors.test.ts` covers camel/snake typed reasons. Updated
    `trading_terminal/README.md`.
  - **Verification:** terminal `npm run check`, `npm test` (140 passed), `npm run build`;
    `scripts/check-docs.py`, `scripts/check-pins.py` and `git diff --check` pass. Working tree
    only, not committed.

- **2026-12-17 — #64d rotated/expired option position lifecycle, labels, action gating and settlement close-out (complete, P1).**
  - **Root cause:** two calendar-only checks retired an old option date before the ledger
    settled it. `k8s_control_plane/src/render.rs::order_system_options_targets` skipped the
    dynamic BFF target whenever the calendar `OptionExpiry` phase was `Delisted`, even if the
    operator's `LiveContract` still reported `Expired`/`Settling`/`Settled`; it now retires only
    when the ledger-aware phase is `delisted` (or the calendar is `Delisted` with no LiveContract
    projection). `k8s_control_plane/src/options_chain.rs::recover_generated_bindings` skipped
    generated series once the calendar was `Settled`/`Delisted`, so a declarative
    `OptionLedgerService` re-apply that reset `spec.contracts` dropped an old date's binding;
    the expiry worker target list then lost the date and could not advance the ledger from
    `ExpiryHalt` to `Settling`/`Settled`, stranding both the worker and historical UI metadata.
    Recovery now keeps every generated binding whose objects still have an active deployment;
    retirement deletes those objects only after the ledger reports `Delisted`.
    The generated binding recovery test covers a calendar-delisted date, and the quickstart
    render test proves dynamic target retention for `Expired`/`Settling` while calendar-delisted
    and removal at ledger `Delisted`.
  - **Terminal:** new pure `trading_terminal/src/lib/historicalOptions.ts` parses the embedded
    snake_case `OptionContractSpec` on `OptionPositionView.contract`, derives historical
    symbol/expiry/strike/right/multiplier/status, normalizes and ranks ledger/target lifecycle
    states (`Trading`, `CloseOnly`, `ExpiryHalt`, `Settling`, `Settled`, `Expired`, `Delisted`),
    and builds settlement-progress notes plus action-blocked reasons.
    `OptionsPage` resolves every position row's symbol/status/settlement note, labels history and
    settlement rows through the retained catalog/position metadata, renders lifecycle and
    unavailable-selection banners (Clear selection when there is no BFF target), disables
    blocked actions, and resolves an explicit selection strictly by contract id so a rotated/expired
    contract never auto-retargets to another live ATM contract; clearing the selection keeps the
    ticket empty (`data-options-selection="cleared"`) instead of auto-selecting, while expiry-tab
    switching picks the new expiry's nearest row only when the selected contract remains in the
    live chain, and deep links to unavailable contracts stay blocked. `OptionsBottomTabs` shows status badges and
    settlement notes and disables Add margin/Close with reasons; `OptionTicket` shows the combined
    lifecycle badge/notice, gates new risk and reduce-only by the combined state (ledger
    `ExpiryHalt` still allows reduce-only close, `Settling`/`Settled`/`Expired`/`Delisted` block
    it), disables Add margin outside trading/close-only/listed, and shows the unavailable notice
    without rendering a stale ticket. `options_invalid_order` 400s map to actionable
    contract/status/position copy in `deskErrors.ts`.
  - **Tests/docs:** new `historicalOptions.test.ts` plus `options.test.ts` selection-safety and
    `deskErrors.test.ts` mapping coverage; `order_system` overview/contract test asserts the
    embedded `ExpiryHalt` contract spec/status read-back. Updated `docs/options/OPTIONS_TRADING_UI.md`,
    `docs/options/OPTIONS_DAILY_EXPIRY.md` and `trading_terminal/README.md`.
  - **Verification:** terminal `npm run check`, `npm test` (133 passed), `npm run build`;
    `order_system` fmt/clippy `--locked`/full tests (155 passed); `k8s_control_plane`
    fmt/clippy `--locked`/full tests (401 lib + 9 main + 4 backup_bundle + 4 backup_cronjob +
    12 quickstart passed); `scripts/check-docs.py`, `scripts/check-pins.py` and
    `git diff --check` pass. Working tree only, not committed.

- **2026-12-17 — #64c options chain outage fallback, REST quote merge, WS resilience, batch marks and BBO stability (complete, P1).**
  - **Chain loader:** `useOptionsChain` now issues one bulk chain snapshot per underlying
    (pricer-backed); a failure never fans out over the configured targets and retries with
    jittered bounded backoff 1 s → 2 s → 5 s → 15 s → 30 s max plus a circuit-breaker flag.
    Legacy ledger-only targets use a capped per-target fallback only after the primary read
    succeeds. Last-good rows stay visible with a degraded header chip, retry banner and
    Retry-now action; the full REST BBO/mark/IV/Greeks/stress/volume/OI/ts projection is merged
    into catalog rows and live WebSocket marks override it (zero BBO clears only when the frame
    carries BBO). New pure helpers live in `trading_terminal/src/lib/optionsChain.ts`.
  - **Selected-contract feed:** `useOptionsMarket` dependencies are stable feed/contract
    identities; `MarketFeedProvider` coalesces wanted-set mutations and de-dupes identical
    `setWanted` sets so selection does not churn subscribe/unsubscribe pairs or replay
    snapshots. A 1.8 s no-depth watchdog falls back to `/eapi/v1/depth`+`/trades` while keeping
    the WebSocket subscribed and yields back on the next depth snapshot; tape IDs are de-duped.
    `bookTicker` payloads without an `e` field are recognized in spot/perp and options feeds;
    the ladder badge/copy distinguishes waiting depth, BBO-only, empty and stale states, and
    feed readiness requires a depth snapshot when no status frame is present.
  - **Mark/OI scale:** market data adds the additive `<underlying>@optionMarkPrice@batch`
    stream (one frame per tick carrying every contract, advertised in `/info` and cached for
    late subscribers) while retaining the singular per-contract stream for legacy/Binance
    clients (built only when subscribed). The terminal prefers the batch stream, handles both
    mark payload shapes and accepts both OI payload conventions; open-interest rows publish as
    cached latest batches replayed on subscribe, and perp ContractStats prefers the live
    `markPriceUpdate.openInterest` with state fallback.
  - **Tests:** new terminal `optionsChain.test.ts` (backoff sequence, mocked 503 one request per
    interval, no pricer fanout, bulk/capped legacy reads, REST merge, WS override, filters,
    degraded copy), `contractStats.test.ts`, extended `book.test.ts`/`optionsMarket.test.ts`;
    market-data unit/integration tests cover batch mark framing/cache and late OI replay.
    Verification: terminal `npm run check`/`npm test` (27 files, 124 tests)/`npm run build`;
    `market_data_system` fmt/clippy/`--locked` tests (149 lib + 9 register + 5 main + integration
    archive 1 + discovery 10/3 ignored + history 48 + parity 1 + ws 45), `scripts/check-docs.py`,
    `scripts/check-pins.py` and `git diff --check` pass. Working tree only, not committed.

- **2026-12-17 — #61i live observation-backed plans, dry-run diff and dynamic symbol counts (complete, OPS-03).**
  - **Live observations:** new `observe.rs` assembles shard observations from Kubernetes pods
    (actual container images, pod readiness, release annotations), engine `/health`+`/metrics`+
    `/pretrade/status` probes (leaders, bootstrap state, voters, applied index, applied config) and
    CR status, with the `match-backup-status` timestamp applied for shard plans; market-data
    observations combine the Deployment/pods, `/ready`+`/metrics`+`/discovery/status` symbol
    feed/quarantine state and CR status. `GET`/`POST` plan endpoints default to this live
    observation and return `observationSource`/`observationOrigin` (`kubernetes` or
    `catalog-status`)/`observationWarnings`/`observedAt`; `?scenario=…` and `scenario` remain an
    explicit secondary simulator labeled `simulated`. Manager RBAC adds read-only
    `apps/deployments` `get,list`.
  - **Dry-run/diff:** `POST /api/v1/dry-run` (`kind`, `name`, `action` patch/upgrade/scale/
    rollback/pause/resume/noop, `spec`/`patch`/`image`/`release`/`replicas`/`minReplicas`/
    `maxReplicas`) validates a catalog clone, mirrors key endpoint guards, renders target manifests
    and returns field-level `catalogDiff` + `manifestDiff`, `beforeSpec`/`afterSpec`, `rendered`,
    per-pod `capacity` for shards, and the post-change live `livePlan` for shard/market-data
    targets. It never mutates the catalog, applies objects or writes audit rows.
  - **Dynamic market-data symbols:** discovery-enabled services now use the observed symbol set
    (status/live `/ready`) instead of only static feed groups in market-data plans and synthetic
    scenarios; the reserved-plan check no longer fires for discovery-only deployments, and notes/
    verify-feed steps report the full observed ready/total counts (148-symbol regression test).
  - **GUI:** plan tabs default to **live observation** (`live · cluster pods + probes` or
    `live · CR status`) with per-process/feed observation details and probe warnings; synthetic
    scenarios are grouped under a secondary simulator optgroup; **Dry-run change diff** buttons in
    the shard and market-data plan tabs render validation errors, catalog/manifest field diffs and
    the post-change live plan. Docs updated in README, KUBERNETES_CONTROL_PLANE and RUNBOOK.
  - Verification: `k8s_control_plane` fmt/clippy/`--locked` tests (399 lib + 9 main + 4
    backup_bundle + 4 backup_cronjob + 12 quickstart), inline GUI `node --check`,
    `scripts/check-docs.py`, `scripts/check-pins.py` and `git diff --check` pass. Working tree
    only, not committed.

- **2026-12-17 — #61h backup/DR visibility for ledgers and quickstart (complete, OPS-08).**
  - **Backup-status API by kind + name:** `GET /api/v1/backup-status` now accepts
    `?kind=<shard|ledger|perp-ledger|option-ledger>&name=<target>` (legacy `?shard=<name>` kept)
    and validates the target in the matching catalog map (`shard_not_found`,
    `ledger_service_not_found`, `perp_ledger_service_not_found`,
    `option_ledger_service_not_found`; invalid kinds/conflicts return `400`). Rows now carry
    `kind`/`name` (with `shard` retained as the name alias), and `not-configured` responses
    explicitly state that the quickstart overlay has no scheduled backup Jobs.
  - **Ledger visibility:** spot/perpetual/options views seed backup status for every cell into a
    `Backup` table column (cached 15s) showing verified/stale/not-configured plus bundle/drill
    ages and stale-reason count; the shared **details** modal renders the full status, bundle,
    signed drill, limits, reasons, and a read-only runbook/CLI block. The shard backup tab now
    uses the same shared cards/details.
  - **Quickstart warning and runbook:** not-configured backup views show a prominent
    **no verified backup or restore drill is published** warning explaining that quickstart
    ships without backup CronJobs; quickstart kustomization/docs state the same. Added
    `GET /api/v1/backup/runbook` (`?doc=recovery` serves `docs/RAFT_BACKUP_RESTORE.md`) and
    linked it with copyable `backup`, `backup-verify`, `restore --drill` and `backup-status`
    commands. The manager remains read-only for backup execution (no trigger).
  - **Scheduled backup kind:** `deploy/backup.yaml` adds `BACKUP_KIND` (default `shard`) and
    passes `--kind "$BACKUP_KIND"` so the same CronJob template covers spot/perp/options ledger
    cells; docs explain `BACKUP_SHARD` target-name + `BACKUP_KIND` usage and note that stateless
    market-data/order-system/terminal services rely on catalog CRD backups.
  - **Tests/docs:** API tests cover ledger kinds, legacy shard query, error codes and the runbook
    route; backup view and CronJob manifest tests cover kind/name and `BACKUP_KIND`; GUI tests
    assert the backup modal, ledger `Backup` columns, caching, quickstart warning and runbook
    links; README, KUBERNETES_CONTROL_PLANE, RUNBOOK and quickstart docs updated.
  - Verification: `k8s_control_plane` fmt/clippy/`--locked` tests (390 lib + 9 main + 4+4+12
    integration), `scripts/check-docs.py`, `scripts/check-pins.py` and `git diff --check` pass.
    Working tree only, not committed.

- **2026-12-17 — #61g destructive-action guards and confirmations (complete, OPS-09).**
  - **Unified guarded-action dialog:** the GUI now uses one modal for destructive/active actions
    with target, action, impact text, current→target diff, typed resource-name confirmation,
    optional change reason and approval ID (sent as `X-Audit-Reason`/`X-Approval-ID`), and
    action-specific fields. Native `window.prompt`/`window.confirm` are gone. Order-system
    pause/start, symbol stop/start (with rolling-restart checkbox), shard upgrade/simulate,
    market-data/shard/ledger/terminal rollbacks, spot/perp/options upgrades (image picker +
    options release fields) and option-ledger scale/pause/resume/delete all use it.
  - **Option-ledger delete guard:** `DELETE /api/v1/option-ledger-services/{name}` requires typed
    confirmation (`?confirm=<name>` or `X-Confirm-Name`), a paused cell (`spec.paused=true`), no
    referencing `OrderSystem` options target (cluster DNS/name/port/URI matching), and either a
    fresh verified backup status or `?acknowledgeBackup=true`; failures return typed
    `confirmation_required`/`option_ledger_not_paused`/`option_ledger_referenced`/`backup_required`.
    Added `POST .../pause` and `POST .../resume` (no-op rows audited; renderer scales voters and
    workers to zero while paused) plus GUI pause/resume/delete buttons.
  - **Simulate live-mode gate:** `POST /api/v1/shards/{name}/simulate` now returns `409
    simulate_live_mode` when `store.mode() == "crd"`; the GUI hides **Apply simulated status** and
    explains why, while JSON/memory demos retain the guarded demo action.
  - **Rollback where supported:** added `POST /api/v1/ledger-services/{name}/rollback`, `POST
    /api/v1/perp-ledger-services/{name}/rollback` and `POST /api/v1/trading-terminals/{name}/rollback`
    (reversible previous-image swap, paused/pending guards, scoped validation, audit rows); GUI
    rollback buttons respect `previousImage` availability, and option-ledger rollback now rejects
    paused cells.
  - **Tests/docs:** new API tests cover delete guard order (confirm → pause → dependency → backup →
    delete), pause/resume, rollback for spot/perp/terminal and CRD simulate helper; GUI tests assert
    the guarded modal, no native dialogs, new picker/rollback/delete controls and simulate hiding.
    Updated README, KUBERNETES_CONTROL_PLANE and RUNBOOK.
  - Verification: `k8s_control_plane` fmt/clippy/`--locked` tests (388 lib + 9 main + 4+4+12
    integration), `scripts/check-docs.py`, `scripts/check-pins.py` and `git diff --check` pass.
    Working tree only, not committed.

- **2026-12-17 — #61f durable complete control-plane audit (complete, OPS-07).**
  - **Durable append-only store:** `--audit-log` (`CONTROL_PLANE_AUDIT_LOG`) writes JSONL rows with
    `fsync` per mutation; startup replays complete rows, truncates a torn trailing line and fails
    closed on mid-file corruption. The CRD manager bootstraps the log independently of etcd/CRDs,
    and the JSON catalog merges/continues IDs. The base manager and quickstart Deployments pass
    `/data/audit.jsonl` and mount `1Gi` PVCs (`match-manager-audit`/`quickstart-manager-audit`);
    the logger remains single-writer.
  - **Attribution and diffs:** rows carry `actor`/`source`, request ID, action, target, detail,
    reason, operation ID, approval ID, `atMs`, before/after entity snapshots and field-level
    `added`/`removed`/`changed` diffs. Trusted gateway headers (`X-Actor`/`X-Forwarded-User`/
    `X-Auth-Request-User`, `X-Audit-Reason`/`X-Operator-Reason`/`X-Reason`, `X-Operation-ID`,
    `X-Approval-ID`) flow through a task-local request context (verified-identity auth remains
    #61a); `Store::mutate` attaches diffs and logs a `mutate-catalog` fallback for unclassified
    changes.
  - **Complete coverage:** every mutating API path records an action row, including previously
    missing option-ledger create/update/delete/scale/upgrade/rollback, spot/perp ledger
    create/upgrade, perp create, order-system create/start/pause, market-data create and terminal
    create, plus no-op lifecycle requests (`unchanged`). Non-GET engine/spot/perp/options console
    proxy actions record `console-*` rows with request/response payload and status; reads do not.
  - **API/UI:** `GET /api/v1/audit` filters by actor/action/target/q/requestId/operationId/
    approvalId/from/to with `limit`/`offset`, `total`/`hasMore`/`nextOffset`/`persistent`;
    `GET /api/v1/audit/export` exports filtered CSV, JSONL or JSON. A dedicated GUI **audit** view
    adds the filters, paging, expandable before/after diffs, export links and sidebar shortcut.
  - Verification: `k8s_control_plane` fmt/clippy/`--locked` tests (384 lib + 9 main + 4+4+12
    integration), `python3 scripts/check-docs.py`, `python3 scripts/check-pins.py` and
    `git diff --check` pass. Working tree only, not committed.

- **2026-12-17 — #61b–#61e control-plane operator review fixes (complete).**
  - **#61b (OPS-02)**: `GET /api/v1/shards/{name}` now derives the observation and
    `engineConsoles` (`pod`, `podName`, `leaderAddr`, `url`, `proxyUrl`) from CR status
    (`SymbolShard.status.symbols`, `SymbolDeployment.status`, `SymbolRoute.status`) by default
    with `observationSource: "live"`; `?scenario=…` is explicit synthetic demo/preview mode
    (`observationSource: "simulated"`). The GUI labels live CR status vs simulated scenarios and
    keeps CRD mode live; tests assert console pods match CR leaders/fallback route addresses.
  - **#61c (OPS-04)**: the console proxy rewriter handles double/single/backtick template-literal
    URLs, `/health`, `/events` and relative `api/…`/`./api/…` fetches; `ConsoleOptions` gained
    ledger host/port overrides; end-to-end proxy tests exercise the actual spot/lite assets,
    forward spot order search, all spot action endpoints, perp/options `/api/summary` and
    `/api/lookup`, and rewrite assertions.
  - **#61d (OPS-05)**: reserved containers and supervisor shards render only ConfigMap/PDB/
    NetworkPolicy (no Services, StatefulSet, pods or PVCs) until first placement; all-disabled
    supervisor shards prune workload while retaining PVCs; last-child stop/start emits
    remove/materialize workload steps; reserved drops report `pvcs: []` and no storage step;
    `scripts/operator-acceptance.sh` `reserved` phase now creates a supervisor shard and checks
    no STS/Services/pods/PVCs/retention markers before/after drop; GUI drop hint/toast updated.
  - **#61e (OPS-06)**: live-symbols API now merges `/discovery/status`, `/ready` and `/metrics`,
    labels synthetic/pseudo streams and excludes them from tradable denominators, fills
    `streams`/`subscribers` (metrics fallback), returns enriched `quarantined` entries with
    reason/attempts/retry/age, `counters`, `partialErrors` (failed endpoints, unhealthy tasks,
    degraded history, disconnected discovery transport) and `summary`; quarantined rows no longer
    report `history_ready: true`. `market_data_system` `/ready` (and `/metrics`) now emit
    `synthetic`, `symbol_id`, `streams` and `subscribers`. The GUI live-symbols tab renders
    quarantine cards/list, discovery counters, partial-error warnings, pseudo badges, subscriber
    counts plus search/filter/page-size/prev-next pagination; tests cover merge/summary/partial
    errors, ready fields and GUI controls.
  - Verification: `k8s_control_plane` fmt/clippy/full tests (376 lib + 8 main + 4+4+11
    integration), `market_data_system` fmt/clippy/full tests (148 lib + bins + all integration
    suites), `order_system` fmt/clippy/full tests (153) and `check-docs.py`/`check-pins.py` pass.
    Working tree only, not committed; the live OrbStack acceptance phase was not run here.

- **2026-12-17 — Live terminal trader/market-maker reports triaged into #64 (#64a–#64o).**
  Consolidated every file under `reports/` into TODO without source changes:
  `2026-12-17-terminal-trader-experience.md` (3 P0/5 P1/12 P2 + enhancement backlog),
  `2026-12-17-live-terminal-mm-trader-review.md` (TMR-01–TMR-12 + MM enhancements) and
  `2026-12-17-options-terminal-rereview.md` (OPT2-01–OPT2-08 + roadmap). New pieces: P0 #64a
  (order-state BFF cache/private-patch reconciliation, covering experience P0-1–P0-3/P1-5) and
  #64b (pending/HALTED options lifecycle gating and tradingStatus consistency, TMR-01/OPT2-01/
  P1-2 residual); P1 #64c (options chain fanout/backoff/REST fallback/WS churn/bookTicker),
  #64d (rotated/expired option positions, Close gating and settlement close-out), #64e (options
  order/exercise history adoption/pagination/labels) and #64f (notification account scoping/copy/
  dedupe); P2 #64g (ticket seeding/ATM/All-expiry window/reduce-only close), #64h (responsive/
  mobile/clipping/touch), #64i (Greeks/precision/risk/debug copy), #64j (session persistence/
  multi-tab inactive state/build reload/query params), #64k (wallet/options polling and transfer/
  margin status) and #64l (perp order freeze/economics); P3 #64m (accessibility/keyboard/tab semantics), #64n (spot/perp history chronological ordering)
  and #64o (quickstart/liquidity-rs simulator user-ID isolation). Existing notes updated for
  #60s/#63n enhancement backlogs, #62f/#62g/#62h roll/observability/fault-injection coverage and
  #63d/#63e/#63h/#63k terminal-adoption residuals; #61b was in progress at triage time and is now
  complete below; #62e stays complete in History (covers the TMR-08 pricer/index-feed incident).
  At triage the ranked table was renumbered to 64 items: 2 P0 (lab-ranked), 20 P1 (18
  active/partial, 2 blocked), 28 P2 (27 active/partial, 1 deferred) and 14 P3; closing #61b–#61e
  later left 60 items (2 P0, 16 P1, 28 P2, 14 P3).

- **2026-12-17 — #62e options pricer and index-feed dependency resilience (complete).**
  `options-pricer` now starts its HTTP listener without waiting for the ledger/network: `/health`
  is always 200 and reports `starting`/`ok`/`degraded`, while `/ready` waits for the first snapshot
  and then stays 200 during a bounded degraded cache grace (`--degraded-max-age-ms`, default
  300000 ms; 0 disables the grace), returning the underlying/mark age, `healthy`, `degraded`,
  `sourceError`, `lastAttemptMs` and `lastSuccessMs`. Ledger contract verification, batched epoch
  discovery and risk-policy publication run as background retry loops with bounded backoff
  (500 ms → 10 s) instead of blocking startup; `verify_contracts`/`ledger_epoch` use one
  `contracts`/`contract_risks` read. Failed source refreshes retain the last-good snapshot and
  mark `mark_view`/chain/mark/surface degraded with the original timestamp and `source_error`
  (previous code left `mark_view.healthy` true), while checkpoints stop until fresh data returns;
  HTTP fetches retry `--source-retries` (default 1) with `--source-timeout-ms` (3000) and
  `--source-retry-delay-ms` (150), and quote sources fall back across files/URLs when one fails.
  Metrics add `source_recoveries`, `contract_reload_errors`, `last_attempt_ms`,
  `last_success_ms`, `snapshot_age_ms`, `source_error`/`sourceError` and `nats_connected`; raw
  refresh warnings throttle per error class. Contract reload now reads the file once and hashes
  the same bytes it parses, skips verification/log/counters when the terms are unchanged, and
  backs off rejected reloads 500 ms → 10 s. `options-risk` `RiskWorkerSet` aggregates failures
  by error class (one warning per 60 s, `suppressed_errors` in stats) instead of one WARN per
  contract per tick. The quickstart `feed.py` writes a seed fallback snapshot and a
  `feed-heartbeat` before any network call, refreshes the heartbeat on its own thread, leaves
  market-file timestamps unchanged during an outage so the pricer ages them out, and the
  index-feed probe checks the heartbeat with `timeoutSeconds: 3`; `scripts/options-qqq-feed.py`
  and `k8s_control_plane/deploy/options-qqq-pricer.yaml` return real underlying/quote timestamps
  and keep `/health` live while `/ready` reflects freshness. The BFF mark payload passes through
  `degraded`/`sourceError` additively. Tests cover transient HTTP retry, contract-reload dedupe,
  risk-warning throttling, startup liveness/readiness, and an end-to-end
  `upstream_outage_degrades_serves_cached_snapshot_and_recovers` outage → degraded cached chain
  and readiness → cache expiry → recovery flow with `source_errors`/`source_recoveries`; full
  options_ledger, order_system and k8s_control_plane fmt/clippy/tests pass.

- **2026-12-17 — #62d order-BFF liveness hang and availability hardening (complete).**
  Root-cause analysis found `/ready` rebuilt all 148 target infos on every probe and
  `/api/v1/backends`, `/api/v1/state` and the exchange-info handlers awaited a sequential
  `refresh_effective_phases` fan-out over every ledger-backed target (up to 146 options targets ×
  750 ms on an unreachable ledger) on the shared Actix worker runtime, while `EventHub` watchers
  (spawned from request handlers) ran on that same current-thread worker and the Actix listen
  backlog was 1024; under 148-target/private-socket bursts `/health` could miss the 1 s probe
  deadline and kubelet killed the BFF.
  `order_system` now has `health::HealthServer`, a dedicated OS-thread listener (`--health-addr`,
  rendered at `port + 1` with `health` container/Service ports) serving `/health` and `/ready`
  from `HealthState` atomics; the main routes remain and `/ready` is O(1) (`ready_payload` reads
  the atomic target count, updated on reload). The ledger close-only phase overlay is now a
  coalesced background task (`run_phase_refresher`) with bounded concurrency (16) and one shared
  lazy `OptionLedgerClient` per ledger address across the entire options chain; request paths
  call non-blocking `trigger_phase_refresh()` and `backends_resolved` resolves targets with
  bounded concurrency. `EventHub::spawn_watch` runs per-target watchers on the startup runtime
  instead of the Actix worker; `LoadShed` middleware caps concurrent non-probe requests
  (`--max-inflight-requests`, default 1024) and returns a retryable `503 overloaded`
  envelope with `Retry-After: 1`, exempting `/health`, `/ready` and `/metrics`; the main listener
  backlog is 4096 (`--backlog`). `/metrics` adds `order_targets`, `order_health_ready`,
  `order_http_inflight_requests`, `order_http_peak_inflight_requests`,
  `order_http_max_inflight_requests`, `order_http_admitted_requests_total` and
  `order_http_shed_requests_total`. The renderer pins `--workers` to 2–8 from the CPU limit,
  probes the dedicated `health` port (`startupProbe /health` 2 s period/timeout, `readinessProbe
  /ready` 3 s period/2 s timeout/3 failures, `livenessProbe /health` 10 s period/3 s timeout/6
  failures), and the quickstart `OrderSystem` now requests `100m` CPU with `maxReplicas: 3`.
  Tests: `health::tests::dedicated_listener_answers_health_and_ready_from_atomics`,
  `load_shed::tests::{limiter_tracks_admission_peak_release_and_rejection,middleware_sheds_excess_work_but_never_probe_paths}`,
  `state::tests::{ready_payload_is_o1_and_tracks_target_reloads,ledger_phase_refresh_never_blocks_catalog_reads}`,
  `error_contract_test::{health_and_ready_routes_are_cheap_and_report_targets,metrics_reports_targets_and_request_shedding_counters}`
  and renderer `order_system_renders_hpa_and_rolling_shards` (health port/args/probes/Service
  port); full `order_system` and `k8s_control_plane` fmt/clippy/tests pass. Standalone soak with
  148 targets/148 private sockets and 4 catalog load workers: 148/148 connected, 0 drops, 0 probe
  failures (81 probes, p50 3.83 ms, p99 7.63 ms), 3,680 catalog requests with 0 errors.

- **2026-12-17 — #62b transient dependency quarantine recovery and readiness consistency (complete).**
  `market_data_system` now retains retryable source/feed-start quarantine documents
  (`source start failed`/`feed start failed`, including TDengine/history materialization) with
  `attempts`, `first_seen_ms`, `next_retry_ms` and exponential backoff from `--discovery-retry-ms`
  (default 500 ms) to `--discovery-retry-max-ms` (default 30000 ms); the discovery controller
  retries due entries every tick, preserves authoritative file/K8s/NATS-KV membership, clears the
  quarantine on success and increments `retry_attempts_total`/`quarantine_recovered_total`.
  Validation/conflict/identity/limit failures stay non-retryable. Sticky feed semantic errors are
  mirrored into the discovery live state (`state: "quarantined"` with `quarantine_reason`) and
  clear on retire/new generation. `/ready` reports `quarantined`/`quarantine_reason` per symbol,
  emits placeholders for runtime-less quarantined registrations, and exposes
  `discovery.quarantined`/`quarantine_recovered_total` plus the record list; `/metrics` and
  `/discovery/status` expose active `quarantined`/`feed_quarantined` counts, retry/recovery
  counters and per-symbol fields. The manager `merge_live_symbols` requires both discovery and
  runtime readiness, adds quarantine-only rows and the live-symbols tab renders quarantined
  counts/badges/reasons/attempts; the operator feed gate rejects a quarantined discovered symbol.
  Added `MarketDataDiscoveryQuarantined` and `MarketDataFeedQuarantined` Prometheus alerts.
  Tests: discovery unit (`transient_feed_start_failure_retries_and_recovers`,
  `feed_semantic_quarantine_is_visible_in_discovery_status_and_metrics`), integration
  `tests/discovery.rs::transient_feed_start_failure_retries_with_backoff_and_recovers` (failure →
  backoff without hammering → recovery → ready), manager merge/quarantine-only unit test and
  operator quarantined-feed gate test.

- **2026-12-17 — Options expiry tabs/chains restored.** Re-applying the quickstart
  `OptionLedgerService` manifest had reset `spec.contracts` to the 20 static bindings while the
  generated 12-17/12-18/12-21 chains kept running; the operator could no longer materialize them
  because the planner re-centered the dates and hit immutable `TradingSymbol` conflicts, leaving
  the BFF catalog at 20 contracts and the terminal with only the 12-25 expiry. `options_chain`
  now recovers generated bindings from live `OptionSeries`/`TradingSymbol`/`SymbolDeployment` CRs
  (skipping delisted/settled dates) before planning, so manifest re-applies self-heal; the
  quickstart service was restored to 146/146 contracts and the terminal expiry strip shows
  All/12-17/12-18/12-21/12-25. `defaultOptionExpiry` now defaults a fresh page to the nearest
  expiry with a `trading` contract while keeping all listed expiries selectable. Added
  `recovers_generated_bindings_after_binding_list_is_reset` and
  `tests/optionLifecycle.test.ts`; rebuilt and rolled `quickstart-operator` and `quick-terminal`.

- **2026-12-17 — Reports directory cleanup.** Removed three superseded reports: the 2026-12-16
  BFF/market-data interface review (its #63a–#63m items are complete and the acceptance matrix
  lives in `docs/BFF_MARKET_DATA_CONFORMANCE.md`), the 2026-12-17 publish-images build review (the
  old per-target builder was replaced by `scripts/publish-images.sh`'s single-solve BuildKit
  bake), and the 2026-12-17 terminal/BFF symbol-API audit (its polling/routing findings were
  superseded by the #63g/#63h metadata landing, exchangeInfo catalog and quickstart ingress front
  door). Kept the current live terminal reviews
  `reports/2026-12-17-live-terminal-mm-trader-review.md` and
  `reports/2026-12-17-terminal-trader-experience.md`; inbound links/TODO references updated.
  A third report (`reports/2026-12-17-options-terminal-rereview.md`) was later added and all
  three were triaged into #64 in the entry above.

- **2026-12-17 — Quickstart 8080/8099/18081 ingress front door.** `deploy/quickstart/ingress.yaml`
  (included by the kustomization) declares the three quickstart Ingress hosts
  `terminal/console/orders.match-quickstart.example`. `scripts/quickstart-orbstack.sh` installs the
  shared ingress-nginx controller when needed and starts the detached Docker container
  `match-quickstart-frontdoor` (`--restart unless-stopped`) publishing loopback 8080 (terminal),
  8099 (control plane) and 18081 (order BFF, service port 24300); each listener rewrites `Host`
  and `Origin` so the manager/BFF same-origin checks accept browser mutations, and WebSocket
  upgrades stay open. `status` reports the container, `down` removes it, `--no-forward`/`--no-ingress`
  skips it, and `scripts/quickstart-port-forward.sh` is removed (legacy pids file cleanup kept).
  Live OrbStack verification: terminal 200, manager health 200, order BFF health 200, manager/BFF
  same-origin POSTs accepted (direct ingress loopback Origin refused with 403), `/md/ws` on 8080
  returned `101 Switching Protocols`, and no `kubectl port-forward` shells remain. README/README_CN,
  control-plane README, RUNBOOK and `tests/quickstart.rs` updated.

- **2026-12-17 — #42 leader-read-offload close-out; terminal Binance API/history cleanup.**
  #42's implementation (leader-anchored `ReadLinearizable`, follower `StreamEvents`, `min_applied_index`
  reads, follower-preferred ledger reads, `Prefetch`/`min_seq` barriers) was already landed; the
  remaining 1 Hz desk state-poll measurement was superseded by #59's event-driven terminal (one
  initial state read, then private-stream patches; payload ceilings measured 2026-12-14), and the
  follower-read benchmark row is recorded in `docs/PERFORMANCE.md` (2026-11-11). Closed #42.
  Terminal/API cleanup landed: the three Binance `exchangeInfo` documents are the single catalog
  source, `/demo/api/target-phases` and terminal `/md/info`/`/md/ready` calls are removed, BFF
  native routes are under `/api/v1/*` (legacy `/demo/api/*` aliases retained), and terminal
  Order/Trade history is request-based (manual **Refresh** button; no event-driven refetch). BFF
  trade history now caches the full retained engine fill window with stable timestamps, so spot
  `myTrades`/perp `userTrades` no longer drop fills older than the last 5k events. Quick image
  builder replaced `scripts/publish-images.sh` with the single-solve BuildKit bake path and merged
  `docker/orbstack.Dockerfile`; removed the quick-suffixed script/Dockerfile variants. The full
  eight-image `./scripts/publish-images.sh` run completed successfully and all `:0.0.38` tags were
  verified in the local Docker store.

- **2026-12-17 — #60c–#60r trading-terminal trader-review follow-ups (complete; #60s partial).**
  Completed the P1/P2/P3 terminal queue from `docs/TRADING_TERMINAL_REVIEW.md` (TERM-101/102/103/104,
  TERM-201/202/203/204/205/206/207/208, TERM-301/302/303/304/305):
  - **State/order isolation (#60c–#60e):** `useDesk` keys the snapshot and last report by
    `(target,userId)`, drops stale responses with a request generation gate, clears per-user
    resources immediately and fixes the `pendingRefresh` closure; 202 intents show an optimistic
    pending row and poll `/demo/api/orders/{intent}` until bound/terminal, and normalized private
    order frames (including nested perp `ORDER_TRADE_UPDATE.o`, now flattened) refresh/patch the
    book and unknown sequences. Ticket form, confirmation summary and result banner reset per
    product/target/user; spot Mid uses exact decimal helpers snapped to the tick (`#60q`); the
    ticket shows a review-before-post summary (side/symbol/price/qty/notional/margin) and clears the
    banner at submit start. Tests: `session`, `orderTracking`, `decimal`, `deskPatch` suites.
  - **Wallet/transfers (#60f/#60j):** the BFF spot `assets` read aggregates every spot-ledger asset
    advertised by the target catalog (including USDT/bridge collateral) through
    `spot_wallet_asset_codes`/`asset_balances`; Wallet validates against the exact source balance,
    floors Max to asset precision, maps plain-text 4xx and leg states, clears stale notices on
    route change, adds route/direction/date filters, pagination and CSV export, and shows a live
    mark/funding panel. Perp quick bridge gets Max spot/Max perp + validation; options Add margin
    gets exact available balance, quick percentages, Max floor, inline validation/friendly errors
    and live mark notifications. Tests: Rust `spot_wallet_asset_codes_include_perp_bridge_collateral`;
    terminal `transfers` suite (including Spot→Perp USDT / Spot→Options USD validation).
  - **Lifecycle/notifications/history (#60g/#60h):** header notification centre with unread count,
    optional WebAudio sound, history and clear; normalized fills/partial/cancel/reject/expire/amend/
    trigger and transfer notifications for spot/perp/options, live ticket banner transitions and
    explicit cancel-reason copy (including reasonless backend cancels as possible mark-band sweeps);
    documented the checkpoint band-sweep auto-cancel in `docs/perp/MARK_PRICE.md`. Orders panel now
    has per-user Trade/Order History sourced from `/api/v3|/fapi/v1 allOrders|myTrades|userTrades`
    with role, fee asset/amount, realized PnL, symbol, filters, cursor pagination and CSV; the raw
    engine event stream is a collapsed debug disclosure. Rust/private tests cover event frames;
    terminal `notifications`/`deskHistory` suites cover formatting/filtering/CSV.
  - **Book/chart/tape and perp conditionals (#60i/#60k):** friendly empty-book state hides the green
    badge and raw protocol note (debug only), precision defaults to the configured tick, `Book seq`
    uses depth/STATUS sequence, chart has sparse/empty guidance and tape side/size filters; order
    book Total toggles base/notional. Perp TP/SL/conditionals gained market-at-trigger vs limit
    execution (BFF accepts a positive reference price for a zero-price Market engine order;
    `ConditionalOrderView` exposes `order_type`), mark trigger reference with last-price explicitly
    shown unsupported, %-move/ROE helpers, OCO pair persistence + automatic partner cancel on
    trigger, conditional edit/replace, cancelled hidden by default and formatted tick/band
    validation. Tests: perp-ledger `market_at_trigger_conditionals_keep_a_reference_price_and_market_engine_order`,
    order-system perp entry test market conditional round trip, terminal `orderValidation`/
    `positionTpsl` suites.
  - **Options and marks/transfers consistency (#60l/#60m):** expiry filter scopes the ticket and
    auto-selects the nearest contract; lifecycle phase drives the badge/admission banner; intrinsic
    IV renders `n/a`; tiny leverage renders `<0.01x`; accepted orders force an overview refresh so
    margin/health records load; transient chain/contract 503s retry with bounded backoff.
    `ACCOUNT_UPDATE` preserves position marks and schedules reconciliation; Wallet keeps the
    mark/funding stream active and shows `—` instead of a fake `0.0000%`. Tests:
    `optionFormat`, `deskPatch`.
  - **Responsive/accessibility/chrome (#60n/#60o/#60p/#60r):** removed the 980 px desktop floor with
    a single-column narrow layout and mobile options bottom sheet, fixed wallet table clipping
    with scroll/wrapping, added focus-visible/sr-only/skip link, page h1 landmarks, aria labels,
    aria-live/status banners and visible focus; hotkeys (`?`, Alt+1–4, Alt+B/S, Esc) and cheat
    sheet, 25/50/75/100% quick buttons on spot/perp/options margin, debug toggle hiding frames,
    engine addresses, feed-source telemetry and raw notes, shared error/time formatters (UTC ISO
    dates/times, consistent grouping) and corrected ledger-backed copy; the GitHub star gate now
    has a persisted Skip/Continue-to-demo path. Terminal `npm run check`, `npm test` (all suites)
    and `npm run build` pass; `order_system` and `perp_ledger` fmt/clippy/tests pass; `check-docs.py`
    passes. The read-only symbol/API audit produced during this round was superseded by the
    #63g/#63h metadata landing and terminal catalog cleanup (report removed). Quickstart image
    version bumped to `0.0.38` for the terminal/order-system/perp-ledger rebuild. Working tree
    only, not committed.

- **2026-12-17 — #63n optional enhancement slice (partial, item stays open).**
  Market-data now publishes the Binance all-market arrays `!miniTicker@arr` and
  `!ticker@arr` from a periodic aggregator over every live non-synthetic symbol (sorted,
  hydrated on subscribe, `--all-market-interval-ms` default 1000 ms, `0` disables); `/info`
  advertises the configured `bar_intervals_ms` dynamically so wider live kline intervals such as
  `5m`/`15m`/`1h` are accepted when enabled on both the engine and the service. BFF adds
  read-only `GET /fapi/v1/positionRisk` projecting isolated position size/entry/mark/uPnL/
  liquidation/margin plus additive `maintenanceMargin`/`equity`/`health`/`adlRank`. Tests cover
  both all-market frames, configured kline subscription, `/info` filtering of synthetic owners
  and the position-risk projection. Optional WebSocket trading API, OCO/order lists, MMP,
  portfolio/SPAN margin views (D19), richer options risk analytics and full Binance SDK
  auth/signing (postponed under #37g/#1b) remain open by design; docs and `check-docs.py`
  updated.

- **2026-12-17 — #63m BFF and market-data interface conformance matrix (complete).**
  Mapped the interface review's ten acceptance checks to runnable lab evidence in
  `docs/BFF_MARKET_DATA_CONFORMANCE.md` and added `scripts/bff-market-data-conformance.sh` (all
  named tests pass without OrbStack). Market-data now serves REST `GET /api/v3/depth` and
  `GET /fapi/v1/depth` from the same shadow book/`lastUpdateId` as WS snapshots (`503` while
  depth is stale), with `rest_depth_matches_ws_snapshot_and_updates` and
  `gap_notice_resyncs_and_recovers_with_fresh_depth` proving injection → resync → snapshot/
  REST recovery. Added `fast_profile_delivers_non_conflated_depth_and_trades` and a fast
  `optionMarkPrice` assertion. BFF conformance fixes/tests: perp duplicate placement now returns
  the same bound accepted order/sequence instead of a 202 (spot/perp/options same-key retries
  exercised through fresh apps/states); spot cancelReplace resolves `origClientOrderId`;
  spot/perp mass-cancel reports persisted `clientOrderId`, proves symbol/side isolation and
  missing/unknown-symbol envelopes; options close-only proves reduce-only placement and cancel
  still succeed while new risk returns `-2010`; fill-history tests assert real timestamps equal
  persisted order timestamps while retaining tradeId/maker-taker/fee/asset checks; spot
  timed-out `PENDING_CANCEL` recovers to terminal after restarting a dispatcher; normalized
  cancel/amend frames retain client id/event cursor. Full order_system and market_data_system
  checks pass; docs synced (`order_system/README.md`, `market_data_system/README.md`,
  `API_REFERENCE.md`, `BINANCE_TERMINAL_PARITY.md`) and `check-docs.py` passes.

- **2026-12-17 — #63l unified rate-limit counters and order-count headers (complete).**
  Added `order_system/src/rate_limit.rs`: one cloneable per-identity limiter with one-minute
  request-weight (default 2,400), ten-second order (300) and one-minute order (1,200) windows.
  Default handles share one process-wide registry so a mapped user's spot, perpetual and options
  traffic accumulates into the same bucket (unsigned API-key traffic hashes the key; public
  traffic uses the `public` bucket); isolated limiters keep unit/custom tests independent.
  `DemoApp` owns the shared handle for `/api/v3/*`, `/fapi/v1/*` and public market-data REST;
  `OptionsApiState` defaults to the same shared handle (custom `with_max_weight` isolates). Every
  success/error response now carries `X-MBX-USED-WEIGHT-1M`, `X-MBX-ORDER-COUNT-10S` and
  `X-MBX-ORDER-COUNT-1M`; order-mutating requests (place/cancelReplace/cancel/delete/all-open
  cancel and eapi order/batch/allOpenOrders routes) charge the order counters, while public and
  history endpoints charge weights (spot/perp/options hand-written weights, public market-data
  read weights, history weights). First over-limit request returns `429` with the shared envelope
  (`-1003` weight / `-1015` order limit), `Retry-After: 1` and `retryAfterMs: 1000`; the next
  over-limit call in the same window escalates to `418` (`IM_A_TEAPOT`) with retry metadata;
  `418`/`-1015` were added to the shared error mapping and Retry-After handling.
  `GET /api/v3/rateLimit/order` and `/fapi/v1/rateLimit/order` return the current 10-second and
  1-minute `ORDERS` rows (`rateLimitType`, `interval`, `intervalNum`, `limit`, `count`). Tests:
  `rate_limit` unit coverage for windows/sharing/isolation/order-limit/429→418/headers,
  `eapi::tests::rate_limit_returns_retry_after` 429→418 headers, and
  `error_contract_test::unified_rate_headers_order_counts_and_rate_limit_visibility` exercises
  `eapi` + spot/perp rate-limit visibility, per-user order count increments and shared headers.
  Docs (`API_REFERENCE.md`, `OPTIONS_BINANCE_API.md`, `order_system/README.md`,
  `BINANCE_TERMINAL_PARITY.md`) and `check-docs.py` updated.

- **2026-12-17 — #63k order and fill history endpoint parity and pagination (complete).**
  Added spot `/api/v3/allOrders` and `/api/v3/myTrades`, perp `/fapi/v1/allOrders`,
  `/fapi/v1/userTrades` and `/fapi/v1/income`, all with `orderId` (exact), `fromId`, `startTime`/
  `endTime`, `limit` (1..=1000), `cursor`/`before` and `X-Next-Cursor`/`X-Has-More` headers.
  Spot order history lists retained ledger intents via the reconciliation projection plus batched
  full views (durable `clientOrderId`/`intentId` and stamped placement timestamps); perp history
  adds a read-only `orders`/`orders_before` ledger key over the retained order map (no snapshot or
  wire change) and decodes JSON-safe views in the client. Fill history attributes each retained
  engine fill to its ledger taker/maker order (client id, intent id, engine timestamp), derives
  deterministic `(log_index, ordinal)` trade ids and fees from the event's real fee asset, and
  replays per-user weighted-average position closes to produce per-fill realized PnL on perp
  `userTrades`; `income` combines those realized PnL/commission rows with completed perp collateral
  bridge transfers (`TRANSFER`) and filters/cursors on an opaque time:id key. Fixed spot/perp
  `PlaceTicket` orders to stamp `Order.timestamp = now_ms()` and unified FULL/order-event trade ids
  to include the event ordinal. Options `historyOrders` now cursor-pages `orders_filtered` with
  time/fromId/orderId filters and headers; `userTrades` adds cursor/before paging over replicated
  fill records; `bill` reads `bridges:user` once per user (deduped across contract targets) with
  currency/asset, recordId, fromId, time, limit and opaque cursor filters; `exerciseRecord` reads
  `settlements:<user>` once with real contract settlement timestamps/seq and symbol/time/cursor/
  limit filters. Tests cover spot allOrders/myTrades + filters/cursor, perp allOrders/userTrades
  realized PnL/income and HTTP headers/error envelopes, and options bill filtering/dedupe;
  docs (`API_REFERENCE.md`, `OPTIONS_BINANCE_API.md`, `order_system/README.md`,
  `BINANCE_TERMINAL_PARITY.md`) and `check-docs.py` updated.

- **2026-12-17 — #63j fast market-data profile, REST parity and options chain delta (complete).**
  Added `order_system/src/market_data_api.rs` and registered the spot/perp public REST projections:
  `/api/v3/depth|trades|historicalTrades|aggTrades|klines|ticker/24hr|ticker/bookTicker` and
  `/fapi/v1/depth|trades|historicalTrades|aggTrades|klines|ticker/24hr|ticker/bookTicker|
  premiumIndex|fundingRate|openInterest`. Depth/trades/aggregates/tickers project from the
  replicated engine book and retained event window (depth up to 200 engine levels; deterministic
  trade ids; oldest-first trades/historicalTrades/aggregates; `priceChangePercent` in percentage
  units); klines validate and proxy to the target's configured market-data `/klines` with the feed
  symbol substituted; perp `premiumIndex`/`fundingRate`/`openInterest` prefer the configured mark
  service, then market-data `/fapi/v1/premiumIndex`, then the replicated perp risk checkpoint
  (`instrument_risk`/`MarkPoint`), reporting `503` shared-envelope errors when unavailable.
  Added `GET /eapi/v1/historicalTrades` reading the retained engine event window with
  `fromId`/`limit` oldest-first and the existing `/eapi/v1/trades` row shape. Documented the fast vs terminal public WS profile, control `id`
  correlation and error codes (`0`/`2`), and the `resync` -> clear book -> REST depth snapshot /
  `depthSnapshot` recovery path in `API_REFERENCE.md`, `order_system/README.md`,
  `market_data_system/README.md` and `OPTIONS_BINANCE_API.md`; existing chain
  `revision`/`updatedSince`/`ETag` and canonical feed identity (#63g/#63h) cover maker polling.
  Tests in `order_system/src/market_data_contract_test.rs` cover both products' endpoints,
  ticker/book/aggregate shapes, `fromId` filters, kline symbol rewrite and mark/funding/OI plus
  market-data fallback; `options_order_entry_test` covers options `historicalTrades`. Docs and
  `check-docs.py` updated.

- **2026-12-17 — #63f unified private user-data stream and listen keys (complete).**
  Shared `ListenKeyStore` (NATS JetStream KV when `--nats-url` is set, process-local fallback
  otherwise) now backs the spot `POST/PUT/DELETE /api/v3/userDataStream`, perp
  `POST/PUT/DELETE /fapi/v1/listenKey`, options `/eapi/v1/listenKey` and native
  `/options/v1/private/listen-key` routes, with `userId`/`listenKey` query, form and JSON parsing,
  live-key reuse, 60-minute keepalive and revocation hooks. `DeskKeyRegistry` and the options hub
  hook into `ListenKeyStore::on_revoke`, so DELETE or expiry sends `listenKeyExpired` (with `u`
  and reason) and closes every local socket carrying the key. `/private/stream`,
  `/ws/<listenKey>` and `/demo/api/private/stream` now share one handler that resolves the
  target/product alias to options or desk and defaults `/private/stream` to options when an
  options target exists; both protocols accept a listen key, while legacy `user_id` remains for
  the demo desk trust model. Options reconnects accept `afterSeq`/`cursor`, replay a bounded
  512-frame per-user ring strictly after the cursor before the connect `SNAPSHOT`, dedupe replayed
  and live frames by a connection-unique `fid`, and emit `RESYNC` when the cursor is out of
  range; all option frames carry `seq`. Desk sockets send a connect `SNAPSHOT` (assets) and keep
  exact-once `after_log_index`/`after_ordinal` EventHub backfill. Normalized
  `executionReport`/`ORDER_TRADE_UPDATE`/`ACCOUNT_UPDATE` frames now carry explicit
  `clientOrderId`, `intentId`, `eventId` and desk `logIndex`/`ordinal`, with real ledger intent
  ids resolved for spot/perp orders. Tests cover shared listen-key create/keepalive/delete across
  products, revocation hooks and desk socket close, option replay/dedupe/gap behavior, product
  alias selection, enriched order frames and event-hub cursor backfill. Docs (`API_REFERENCE.md`,
  `OPTIONS_WEBSOCKETS.md`, `OPTIONS_BINANCE_API.md`, `BINANCE_TERMINAL_PARITY.md`,
  `order_system/README.md`) and `check-docs.py` updated.

- **2026-12-17 — #63i shared BFF error envelope and numeric codes (complete).**
  Added `order_system/src/error.rs` with one `{code,msg,kind,retryable,retryAfterMs,data}` envelope
  and a shared Binance code/kind/retryability mapper. `/api/v3/*`, `/fapi/v1/*` and `/eapi/v1/*`
  return it at the top level (eapi keeps `reason`), mapping previously unmapped perp/options and
  timeout failures to correct statuses/codes (`429/-1003`, `503/-1001`, `504/-1007`, `-1121`,
  `-1018/-2018`, `-2010`, etc.); `429`/`503` now emit `Retry-After: 1` and `retryAfterMs: 1000`
  from every builder. Native `/options/v1/*` and `/demo/api/*` keep the legacy
  `error: {kind,message,leader_id,leader_addr}` wrapper while also exposing the shared top-level
  fields and enriched `error` fields; private WebSocket handshake failures keep their `error`
  string plus the shared envelope and Retry-After. Ambiguous timeouts map to `timeout`/`-1007`/
  `retryable: true` and never report `REJECTED`; options ledger transport failures now map to
  `503/-1001` instead of `502`. Fixture tests (`error_contract_test`) cover spot/perp/options
  routes, `/demo/api` compatibility, 429 admission headers, 503 dependency headers and timeout
  envelopes; existing order timeout tests still return pending states. Docs/`check-docs.py`
  updated.

- **2026-12-17 — #63h explicit trading status, expiry/cutoff metadata and chain conditioning (complete).**
  Added `tradingStatus` (`TRADING`/`CLOSE_ONLY`/`SETTLING`/`EXPIRED`/`HALTED`) with one shared
  mapper over BFF effective phases, ledger contract status and expiry/cutoff timestamps; spot/perp
  and options `exchangeInfo`, `/demo/api/backends`/`state`, native `/options/v1` contract/mark/
  state and every `/options/v1/chain` row now carry it alongside `expiryDate`/`lastTradeTs`/
  `settlementTs`/`cutoffTime` (`lastTradeTs - cutoffMs` when rendered from OptionExpiry),
  `priceTick`/`stepSize`/`multiplier` and precision aliases. The control-plane target catalog
  projects `optionsMultiplier`/`optionsLastTradeTs`/`optionsSettlementTs`/`optionsCutoffTime`; the
  BFF fills them from the ledger contract when a target omits them. Not-trading, close-only,
  settling or post-cutoff option placements return `options_contract_not_trading` /
  `/eapi/v1` `-2010` (`reason: contract_not_trading`) while cancels/reduce-only remain ledger-gated;
  draft contracts now use the same typed rejection. The BFF phase overlay now also covers the
  replicated perp and options close-only gates. `/options/v1/chain` adds family `revision`,
  newest-row `updatedSince`, and a hash `ETag` with `If-None-Match` → `304 Not Modified`. Tests:
  spot/perp/options integration tests assert status/timestamps/stepSize, perp gate overlay,
  close-only `-2010` rejection and chain ETag 304; state unit tests cover the status mapping matrix.
  Docs and `check-docs.py` updated.

- **2026-12-17 — #63g canonical symbol, feed identity and precision metadata (complete).**
  Published one identity/precision contract across `/demo/api/backends`, `/demo/api/state`, all
  three `exchangeInfo` documents, native `/options/v1` and market-data `/md/info`: `symbol`
  (canonical public API symbol), `targetId` (internal BFF target id), `contractId` (options
  contract id), `marketDataSymbol` (feed/topic key), option terms
  (`underlying`/`underlyingCode`, `expiryDate`, `strikePrice`, `side`, `multiplier`) and camelCase
  precision (`priceDecimals`/`priceTick`/`quantityDecimals`/`quantityStep`/`quoteDecimals`) with
  Binance filters retaining `tickSize`/`stepSize`. `BackendInfo` resolves effective precision from
  the replicated symbol config or option contract when a target file omits it; options targets
  publish `marketDataSymbol` again (no longer omitted) and the renderer/target catalog carry
  `optionsMultiplier`. `/eapi/v1/exchangeInfo` now reports the internal target id as `targetId`
  (not the public symbol) and adds the shared metadata. `MarketDataRegistration` and `/md/info`
  carry `target_id`/`contract_id`/`market_data_symbol`/`api_symbol` and `quote_decimals`;
  `/md/info` keeps `symbol` as the WS topic key, adds `marketDataSymbol`/`apiSymbol`/`targetId`/
  `contractId` plus flat terms/precision, and treats `symbol_id` as opaque. Terminal types and
  option-feed resolution prefer explicit `contractId`/`marketDataSymbol`; `/demo/api/*` keeps
  `id`/`target` and snake_case precision aliases and `/options/v1/contract` keeps
  `qtyStep`/`stepSize`. Tests: order-system spot/perp/options integration tests assert every
  surface; market-data discovery/info tests assert identity/precision metadata; control-plane
  render tests assert registration/target metadata. Docs and `check-docs.py` pass.

- **2026-12-17 — #63d options order/position/account query scoping and pagination (complete).**
  Added `orders_filtered` (user, open flag, contract set, side, exclusive `created_seq` cursor,
  limit) and `account_underlying` (underlying-wide account, positions and aggregate margin across
  contracts) read keys/client methods to the options ledger. Native `/options/v1/orders` now
  intersects `symbol`/`target`/`underlying`/`group`/`side`/`expiry_ts` filters, groups matched
  targets by ledger endpoint, rejects limits outside 1–512 and pages with `before`/`cursor`
  (`X-Options-Next-Before`/`X-Options-Has-More`). `/options/v1/positions?underlying=` and
  `/options/v1/account?underlying=` work without a contract target; account returns
  underlying-wide positions and summed initial/maintenance margin/health across all contracts.
  `/eapi/v1/openOrders` cursor-walks every open order on the matched contracts instead of
  per-target 128-row pages that duplicated ledger-wide rows. Tests: order-system mass-cancel
  test asserts symbol/underlying/side/group/expiry isolation, 150-order cursor paging, eapi
  openOrders 150 unique rows, and positions/account across two QQQ expiries while a SPY
  position stays outside the scope. Docs updated.

- **2026-12-17 — #63e real fill-level options trade history (complete).**
  Added replicated user-side `OptionFillRecord` history to `options_ledger` state:
  each engine fill records both the buyer and seller sides keyed by
  `(log_index, ordinal, order_id)` with `trade_id`, order/counterparty ids, user, contract,
  user side, price/volume/gross notional, signed fee + fee asset, `MAKER`/`TAKER` role, realized
  PnL from the position leg, replicated taker timestamp and persisted `clientOrderId`; retention is
  bounded by `FILL_RECORD_LIMIT = 200_000` and removed contracts prune their fills. Snapshot is
  now **v5** (`CanonicalStateV4` and v3/v2 load with empty fill history); the read key
  `fills:<user>:<contract>:<order_id>:<from_id>:<start_ms>:<end_ms>:<limit>` and client method
  `fills` support orderId/fromId/startTime/endTime/limit filtering newest-first. `/eapi/v1/userTrades`
  now returns real per-fill rows (`tradeId`, `orderId`, `intentId`, `clientOrderId`, price,
  quantity, `quoteQty`, signed `fee`/`feeAsset`, `liquidity`, `realizedProfit`, replicated `time`)
  and accepts `orderId`/`fromId`/`startTime`/`endTime`/`limit`; `/eapi/v1/historyOrders` no longer
  drops non-terminal orders and filters by `orderId`/`startTime`/`endTime`/`limit`. Tests:
  options-ledger `fill_records_capture_both_sides_filters_and_realized_pnl` and
  `v4_snapshot_loads_without_fill_history`; order-system options BFF assertions cover real
  maker/taker rows, client ids, tradeId/orderId separation, orderId/fromId/time/limit filters and
  historyOrders filtering. Docs/version badges updated; full options-ledger and order-system
  fmt/clippy/test checks pass.

- **2026-12-16 — #63c scoped mass-cancel and batch completion (complete).**
  Added cursor-based option order reads (`open_orders_before`/`orders_before` read keys and
  client methods) and a shared mass-cancel scope resolver over symbol/target/underlying/group/
  side/expiry, rejecting an empty filter. `OptionsEnforcement::cancel_open_orders` walks 128-row
  pages until empty and returns `{cancelled,pending,errors}` per-order outcomes with persisted
  client ids; `DELETE /options/v1/orders`, `POST /options/v1/orders/cancel-all`,
  `/eapi/v1/allOpenOrders`, `/eapi/v1/allOpenOrdersByUnderlying` and `DELETE /eapi/v1/batchOrders`
  use it, and the eapi batch cap rose to 100. Spot/perp `cancel_all_orders_inner` pages the
  owner's open orders and cancels each with per-order outcomes; `/eapi/v1/batchOrders` and
  `DELETE /eapi/v1/openOrders`-style all-open routes isolate other symbols/underlyings.
  Tests: order-system `options_mass_cancel_is_scoped_and_paginates_past_128` (150 orders,
  repeat pending outcomes, underlying+side, group/expiry, 11-order eapi batch); docs updated
  (`docs/API_REFERENCE.md`, `docs/options/OPTIONS_BINANCE_API.md`, `order_system/README.md`).

- **2026-12-16 — #63a durable clientOrderId lifecycle and origClientOrderId lookup (complete).**
  Appended `PlaceIntentWithClientOrderId`/`PlacePerpIntentWithClientOrderId`/
  `PlaceOptionIntentWithClientOrderId` command variants and per-ledger `client_order_ids`
  maps (spot snapshot v8, perp v9, options v4; older snapshots load with empty maps) and
  persisted the original client id on every order view/status/event projection. Same-parameter
  retries return the existing intent/order, conflicting parameters return `409` (`-2010` in
  eapi), and perp gained the JSON-safe `order_by_client_key` read key/client method. Query,
  cancel and amend resolve by `orderId`/`intentId` or `origClientOrderId` across fresh BFF
  replicas and restarts. Tests: spot/perp/options snapshot round-trips (v8/v9/v4), ledger-order
  entry replica/conflict assertions, perp client-key lookup and options eapi/native persisted
  client-id assertions; docs/version badges updated and `scripts/check-docs.py` passes.

- **2026-12-16 — #63b ACK/RESULT/FULL responses, explicit lifecycle and bounded waits (complete).**
  `/api/v3/order`, `/api/v3/order/cancelReplace`, `/fapi/v1/order` (POST/DELETE/GET) and the
  options `/eapi/v1/order` surface now accept `newOrderRespType=ACK|RESULT|FULL` with bounded
  `waitMs`/`wait_ms` capped at 2 s (`MAX_ORDER_WAIT_MS`; omitted response type keeps the
  backend `--order-wait-ms` compatibility default, explicit RESULT/FULL defaults to 1 s).
  Cancel/amend tickets and routes share the bounded wait and return `202`/`PENDING_NEW` or
  `PENDING_CANCEL`/`PENDING_AMEND` only when unresolved; timeouts are never `REJECTED`. All
  order surfaces project the explicit lifecycle enum (`PENDING_NEW`, `NEW`, `PARTIALLY_FILLED`,
  `FILLED`, `PENDING_CANCEL`, `PENDING_AMEND`, `CANCELED`, `REJECTED`, `EXPIRED`). FULL returns
  fill rows from engine events (tradeId, price, qty, fee/asset, maker) for spot/perp/options.
  Added atomic `/api/v3/order/cancelReplace` (`STOP_ON_FAILURE` aborts before placement when the
  cancel is not terminal; `ALLOW_FAILURE` proceeds). Appended options-ledger
  `RejectCancelIntent`, which clears `cancel_pending` and retires the cancel outbox record
  without closing the order when the engine rejects a cancel; spot/perp rejections already
  clear pending state and BFF responses now surface `cancel_rejected`/`409` instead of a stuck
  pending cancel. Tests: order-system ledger/perp/options entry tests cover explicit waits,
  FULL fills, cancelReplace success/abort, pending cancel/amend and timeout-never-REJECTED;
  options-ledger unit test covers `RejectCancelIntent`; full fmt/clippy/`cargo test` pass for
  order-system, options-ledger (and the other ledgers where touched).

- **2026-12-16 — BFF and market-data interface review folded into TODO (#63).** The read-only
  maker/trader review compared `/demo/api/*`, `/options/v1/*`, the borrowed Binance-shaped
  `/api/v3`, `/fapi/v1` and `/eapi/v1` REST surfaces, the split private streams and
  `/md/ws`/REST market data. Its findings
  are consolidated into #63a–#63n: P1 clientOrderId/lifecycle, scoped mass-cancel/batch,
  order/position and real fill-history queries, unified private stream, canonical
  symbol/feed/status/error contracts and fast market-data/REST parity; P2 history-endpoint parity,
  rate-limit headers and conformance evidence; P3 optional API enhancements (full Binance SDK
  auth/signing stays postponed under #37g/#1b). The ranked queue, priority counts, summaries and
  round-sized work breakdown now track the new parent. No application code was changed by the
  review.

- **2026-12-16 — §2.6 cross-crate Rust duplication cleanup.** Added the lightweight `shared/`
  Cargo workspace with two path-dependency crates: `matchengine-service`
  (`shared/service/`: Kubernetes `Lease` client/manager shared by the ledger ingestor and
  market-data history writer with dynamic symbol add/release; `now_ms`; shared
  SIGINT/SIGTERM `shutdown_signal`/`shutdown_signal_io` used by the ledger/perp/options binaries,
  market-data main and engine main; strict and optional-host action-header/Origin guards used by
  the engine console, ledger console and order-system mutation routes) and
  `matchengine-ledger-kit` (`shared/ledger-kit/`: versioned postcard `WireCodec` framing shared by
  all three ledgers with their existing wire versions retained; generic Raft gRPC transport,
  channel profiles, stream-append piping, snapshot chunking/staging and no-op network; the three
  Raft proto packages kept under their existing names `matchengine.ledger.raft.v1`,
  `matchengine.perp.raft.v1` and `matchengine.options.raft.v1`; generic submit coalescer/group
  commit; shared `forward_status`/`api_addr_from_raft`; snapshot timer helper; generic
  collateral-bridge worker state machine/CLI helpers with product hooks and a spot-ledger
  `SpotBridgeClient` implemented once in `ledger`). Product command/response/snapshot/JSON types, wire/snapshot
  versions, proto API packages and release trains are unchanged. `bridge.rs`/`lease.rs`/`submit.rs`/
  `wire.rs`/`network/{mod,grpc}.rs` in the ledgers are now thin bindings/re-exports; perp/options
  `bridge` and `perp-bridge`/`options-bridge` behavior kept (shared state machine still drives
  both CLIs). Dockerfiles and `publish-images.sh` build engine/ledger/market-data/order-system
  images from the repo root and copy `shared/`; the engine Dockerfiles now use the repo-root
  context. CI gains shared-crate fmt/clippy/`--locked` test and MSRV checks; the supply-chain
  workflow audits the additional `shared/Cargo.lock` (nine lockfiles). Focused shared unit tests
  cover Lease renew/expiry/RFC3339/clock handling and manager handoff, wire framing edge cases,
  submit coalescing/order/weights/errors, redirect metadata, bridge deposit/withdraw transitions
  and failure paths, and snapshot-due/timer timing. Deliberately kept product-local for now:
  `dispatch.rs`, `client.rs`, `api.rs`, `status.rs`, console schema/CSS, snapshot framing,
  leader-aware clients, per-product test harnesses and fee estimates; the proposed
  `matchengine-types`/`matchengine-marketdata-wire`/`matchengine-testkit` crates, a root virtual
  workspace and per-product CLI arg-parser dedup remain follow-ups (see `docs/SHARED_COMPONENTS.md`).
  Checks: shared fmt/clippy/`--locked` tests; ledger, perp/options ledgers, market-data system,
  engine, order-system fmt/clippy/tests; `check-docs.py`, `check-pins.py`, `git diff --check`.

- **2026-12-16 — §2.7 docs consolidation and non-adopted benchmark cleanup.** Condensed the
  superseded design/review/audit documents while keeping durable decisions, migration contracts,
  open items and links: `docs/spot/IN_MEMORY_ASSET_MANAGEMENT.md`, `docs/DEMO_ORDER_SYSTEM.md`,
  `docs/THIRD_PARTY_INVESTIGATION.md`, `docs/perp/PERPETUAL_DESIGN.md`, `docs/AERON_SOLUTION.md`,
  `docs/spot/LEDGER_RAFT_IMPLEMENTATION.md`, `docs/options/OPTIONS_SYSTEM_SURVEY.md`,
  `docs/MARKET_DATA_SYSTEM_AUDIT_2026-11-30.md`, `docs/RAFT_REVIEW.md` and `docs/CODE_REVIEW.md`
  (all current contracts remain in `ledger/README.md`, `perp_ledger/README.md`, `options_ledger/README.md`,
  `order_system/README.md`, AGENTS and the product READMEs; status/version claims cross-checked and
  stale statuses fixed in AGENTS/options_ledger README). Removed the two non-adopted book-layout
  prototype benches plus their `[[bench]]` entries; measured conclusions remain in
  `docs/PERFORMANCE.md` and the `apply_path`/`book_replay`/`replay_mix` gates are untouched.
  Updated inbound/outbound links and descriptions across READMEs and product docs, kept all Chinese
  documentation and synced `README_CN.md`, `docs/zh-CN/PERFORMANCE.md`, `docs/zh-CN/API.md`,
  `docs/zh-CN/MATCH_RESULTS.md` and `docs/zh-CN/PROJECT_STRUCTURE.md`. Checks: no remaining
  prototype references outside the audit report; Markdown relative-link scan clean across the
  repository; `python3 scripts/check-docs.py` and `check-pins.py`; engine bench target check;
  `git diff --check`.

- **2026-12-16 — #60b TERM-002 options quote freshness and stale_risk recovery (complete).**
  The options ledger now accepts a short's `expected_risk_epoch` inside a bounded
  `RISK_EPOCH_ACCEPT_WINDOW` (5) behind the current replicated checkpoint epoch and continues
  rejecting stale/future shorts with `stale_risk`; paid-in-full buys and reduce-only orders do not
  depend on the checkpoint epoch, and the quote is recomputed at apply time with
  `max_initial_margin`/close-only/mark gates still enforced. The terminal shows quote age, quietly
  refreshes the priceable quote every 4 s, and on `options_stale_risk` re-quotes and retries the
  submit exactly once before showing the “review and submit once more” copy
  (`trading_terminal/src/lib/optionQuote.ts`, `OptionTicket.tsx`); actionable copy covers both the
  typed envelope and legacy message errors. Tests: options-ledger
  `risk_epoch_window_accepts_recent_quotes_and_rejects_stale_or_future`; order-system
  `options_order_entry_test` waits >2 s across advancing checkpoints and submits the old epoch
  successfully (then verifies the typed stale/future rejection); terminal
  `optionQuote.test.ts` covers age formatting, detection and bounded retry-once; options-ledger
  full fmt/clippy/tests (86 lib + 16 e2e + HA/pipeline/pricer/status/workers) and order-system
  full fmt/clippy/tests (130) pass. Live OrbStack: checked `matchengine-order-system:0.0.42`
  already carries the latest production order-system source (built after the last source edit) and
  `matchengine-trading-terminal:0.0.51` carries the terminal changes; rolled
  `matchengine-options-ledger:0.0.36` across the options-ledger CR, worker supervisor and pricer
  (resource floor already `256Mi/1Gi`). Live probe: quote `risk_epoch=162912` at 7.5, waited 2.5 s,
  submitted user 1 sell 1 `QQQ-261216-625-C` with the old epoch — accepted and bound at engine
  sequence 312 with `risk_epoch=162915` (3 epochs inside the window), then cancelled to
  `Cancelled` and released the hold.

- **2026-12-16 — #62c spot ingestion retry, logging and metrics hardening (complete).**
  Root cause: engine fills become visible before the dispatcher's separate ledger bind entry, so
  a healthy high-rate stream intermittently sees `Rejected(UnknownSequence)` (live spot-sim
  produced 13–21 WARNs per 30 s while the cursor advanced); the earlier >5 s close-only stall was
  a fill racing a pending amend whose gate stayed latched after the late confirmation. The
  ingestor now deduplicates `ledger ingest stalled` per error class at most once per
  `--stall-log-interval-ms` (`INGESTOR_STALL_LOG_INTERVAL_MS`, default 30 s), logging structured
  cursor/tail/lag/attempts/grace/suppressed/recovery/close-only fields; short bind races are
  metric-only and >1 s stalls emit a recovery INFO. Close-only publication is properly throttled
  (no longer reset on page fetch, which had re-submitted the gate every retry) and a late bind
  never auto-clears the gate. `IngestStats` adds retry/grace/close-only/stall/recovery/standby/
  cursor-lag counters, and `ingestor --status-addr` serves `/health`, `/ready` and
  `ledger_ingest_*` Prometheus metrics; the dispatcher binds each coalesced engine `Batch` chunk
  before sending the next, and the renderer gives spot ingestors `--status-addr
  0.0.0.0:<apiPort+3>` (7103 in the lab), scrape annotations, probes and an observability policy
  rule. Tests: ledger 83 lib tests (including bind-race/grace/close-only throttle/cursor-lag and
  a 100-page/300-rejection soak asserting 1 WARN, 299 suppressed and 0 close-only),
  `ingest_handoff` (Lease handoff + snapshot restart preserve the fail-closed gate and a late bind
  does not reopen it), full integration/cluster/status/backup suites, fmt/clippy; operator 0.0.40
  unit/render tests cover failed-container recovery and resource escalation. Live OrbStack:
  rolled `matchengine-ledger:0.0.38` (voter/dispatcher/ingestor), `quickstart-operator` and
  `quickstart-manager` `0.0.40`; operator logged `resource_recoveries=1`, persisted the options
  voter floor `384Mi/96Mi → 1Gi/256Mi` to the CR and rolled the stale option voter (also left
  `quick-perp-ledger` at its `512Mi/2Gi`). Spot ingestor live `/metrics`: `lease_held=1`,
  `pages=547`, `events=305`, `applied=290`, `failures=27`, `unknown_sequence_retries=27`,
  `grace_expired=0`, `close_only=0`, `stall_warnings=4`, `suppressed=23`, `recoveries=27`,
  `cursor_lag=0`, cursor `129191→129474`; structured WARNs only every ~30 s with suppressed counts
  (2 in ~60 s) versus 13–21/30 s before, standby polling observed during Lease handoff, and
  `/health`/`/ready`/`/metrics` verified on the pod.

- **2026-12-15 — #60a TERM-001 spot gate/phase consistency and live recovery (complete).**
  The ledger now exposes the replicated close-only gate through `LedgerApi.GetTargetStatus`
  (`TargetStatusRequest`/`TargetStatusResponse`, postcard `Option<TargetStatus>`); the BFF caches
  it for 500 ms and overlays it onto `phase` for ledger-enforced spot targets: closed →
  `close_only`, unreadable → `unavailable`, otherwise the configured phase. `/demo/api/backends`,
  `/demo/api/target-phases`, `/demo/api/state` and `/api/v3/exchangeInfo` (`status: BREAK`,
  `isSpotTradingAllowed: false`) agree. The terminal now refreshes the compact phases on Spot,
  Perp and Options, shows a clear “Trading unavailable / close-only” banner, disables spot
  Buy/Sell tabs, ticket fields and submit (perp keeps reduce-only closes), and maps
  `409 ledger_rejected` `target_closed` to “This market is temporarily closed for new orders.
  Existing orders can still be cancelled.” while refreshing phases. `order_system` and ledger
  tests cover the RPC, phase surfaces, closed-order rejection and “phase=trading implies the
  ledger accepts a minimum order”; terminal `deskErrors`/`marketPhase` tests, `tsc` and the Vite
  build pass. Live OrbStack verification with ledger `0.0.36`, order-system `0.0.41` and terminal
  `0.0.49`: closing target 1 via `ledger-cli close-target` made every phase surface report
  `close_only`/`BREAK` and a minimum spot order return `409 target_closed`; reopening restored
  `trading`/`TRADING`, two minimum orders rested (buy 1.20 / sell 1.30) beside the live ladder
  (6 bids/6 asks), and the served bundle contains the new banner/error copy. Live verification
  also exposed an engine dedupe-key collision when an order was reduced and then amended back to
  a previously requested size at the same price/sequence: the duplicate response left
  `pending_amend` unconfirmed and a queued cancel deferred forever. `engine_amend_key` now hashes
  the previous open volume (`ledger` + inline BFF callers updated, unit test added); the stuck
  live cancel was recovered by cancelling engine sequence 144102 and letting the ingestor settle
  it, and ledger image `0.0.37` carries the fix. Rolling `0.0.37` also showed the BFF's ledger
  gRPC channel hanging on the dead pod connection until `quick-orders` was restarted (tracked in
  #62f); after that restart phases are `trading`/`TRADING`, `/demo/api/assets` responds, outbox is
  clean (`pending=0`, lag `0`) and the live book is two-sided (5 bids / 5 asks). Working tree only,
  not committed.

- **2026-12-16 — #62a market-data history/TDengine resilience (complete) and historical-bar accuracy fix.**
  `market_data_system` now bounds/paginates `bar_gaps` reconciliation and retention (ignoring ≤1 µs
  watermark-drop artifacts and resuming durable history without a self-inflicted discovery gap on a
  restart), compacts `bar_state` to one row per symbol, rejects non-positive OHLC/negative volumes in
  `validate_bar`, and routes every TDengine query through a shared timeout/circuit-breaker/backoff
  with retries. `/health` stays 200 with `status: degraded` and a `history` block while store/writer
  problems exist; `/ready` is 503 during an outage and recovers; `/metrics` carries the same block;
  pending/rewound windows recover from the spool. `/klines` and `/bars` no longer fabricate
  zero-priced pre-listing synthetic candles (the source of the apparent negative/zero BTCUSDT perp
  history before the first stored bar); the terminal also filters non-positive history OHLC and caps
  an unconfigured observed-price fallback at 8 decimals. Precision is now carried by the billboard:
  `LiveContract.terms.priceDecimals`/`quantityDecimals` (projected into `MarketDataRegistration`,
  the order-system target catalog/BFF, `/info`, exchangeInfo, and resolved first by the terminal),
  so BTCUSDT perp Mark/Index render at the symbol's 2-decimal accuracy (with volume/lot accuracy
  carried alongside) instead of 18-digit wire values. Live evidence: `quickstart-marketdata`
  `matchengine-marketdata:0.0.40` `/health` `ok`, `/ready` 200 with `input_incomplete_symbols=0`,
  `lagging_symbols=0`, `max_seal_lag_ms=1500`; TDengine unavailable drill (scale TDengine 0→1)
  showed `/health` 200 degraded + `/ready` 503, then breaker closed, pending rows flushed
  (`pending_rows=0`), dropped/watermark counters 0; SQL checks found 0 non-positive bar/price rows;
  `/klines?symbol=btcusdt-perp&interval=5m&limit=500` now starts at the first real bar with 0
  zero/negative rows. Live precision rollout: control-plane `0.0.38` (operator/manager) projected
  `priceDecimals=2`/`quantityDecimals=4` into `LiveContract/perp-btcusdt-perp`, all 148 live
  `MarketDataRegistration` CRs and the `quick-orders` target ConfigMaps; order-system `0.0.42`
  reports `pricePrecision=2`/`quantityPrecision=4`/`priceDecimals=2`/`priceTick=0.01`/`quantityStep=0.0001`
  on `/fapi/v1/exchangeInfo` and `priceDecimals=5`/`quantityDecimals=2` on spot exchangeInfo/backends;
  terminal `0.0.51` rendered `Mark Price 44,759.00` / `Index Price 44,773.05` in headless Chrome after
  `/md/info` exposed the same registration precision for all 148 history symbols; marketdata
  `health=ok`, `/ready=200`, zero quarantined discovery symbols. Focused tests: `market_data_system`
  fmt/clippy/full tests (150 lib + 48 history + WS/etc), `order_system` fmt/clippy/tests (130),
  `k8s_control_plane` tests (359), terminal tests/typecheck/build. Working tree only, not committed.

- **2026-12-15 — OrbStack health sweep opened runtime resilience follow-ups (#62).** The live
  `match-quickstart` sweep found all 40 pods running and manager health `ok` (0 errors, 16 expected
  lab warnings), but exposed active degradation: historical bars stalled after TDengine
  `Query memory exhausted` (bars latest 19:08Z, GBP/USD 13:19Z; ~694k dropped events, 102 lagging
  symbols, ~4.46M `bar_gaps` rows), a symbol stuck quarantined after a transient TDengine
  feed-start failure, repeated spot ingestor `Rejected(UnknownSequence)` warnings after an earlier
  close-only incident, two `quick-orders` restarts from `/health` probe timeouts, and 38
  `index-feed` restarts on stale external quotes. Added P0 #62a and P1 #62b–#62e plus P2
  #62f–#62h to the ranked queue and Round-sized work breakdown. No application code was changed by
  the sweep.

- **2026-12-15 — UI-4 options strategy builder and IV surface (complete).** The chain-first
  options terminal gained a **Strategy & IV** workspace tab. `src/lib/optionsStrategy.ts` holds the
  pure preset/payoff/breakeven and IV-surface model: long call/put, bull call spread, bear put
  spread, straddle, strangle and iron condor use the nearest ATM strike and next wing; custom legs
  are editable and removable; `StrategyPayoffChart.tsx` renders the multi-leg expiry curve with net
  debit/credit, bounded/unbounded max profit/loss and every breakeven; each leg's **Ticket**
  action seeds the ordinary single-leg ticket (atomic combo execution/RFQ remain later work).
  `OptionsIvSurface.tsx` renders a single-expiry call/put smile or a strike × expiry wireframe for
  `All`, with calls/puts/both selection and the underlying marker, computed from the live
  `@optionMarkPrice` chain (no extra BFF/pricer poll); sentinel deep-ITM/OTM IVs below `1e-4` are
  ignored so they cannot flatten the surface. Deep links accept `tab=strategy`. Tests: the new
  `optionsStrategy.test.ts` covers preset strikes/sides, long call/bull spread/short-call payoff,
  breakevens, unlimited tails and IV grouping/filtering; terminal `npm test`, `npm run check` and
  `npm run build` pass. Live validation on the 146-target quickstart cell (local Vite and the rolled
  `matchengine-trading-terminal:0.0.42`) rendered a bull call spread and iron condor with 2/4 legs,
  live net/max/breakeven values, and the 4-expiry/20-strike wireframe; the final live bundle was
  `assets/index-BbxU0NLr.js` with no strategy/surface console errors. Working tree only; not
  committed.

- **2026-12-15 — #2 TDengine 3.3.6.13 live acceptance (complete).** Closed the four remaining
  live checks against the pinned TDengine 3.3.6.13 and fixed the deployment issues they exposed.
  `HistoryStore::ensure_schema` now scales `DURATION` down with `KEEP` (`8h` for a one-day KEEP,
  capped at `10d`) so TDengine's `KEEP >= 3 * DURATION` rule no longer rejects a short retention;
  `tdengine_shortened_keep_returns_410_and_rejects_a_longer_expectation` creates a `KEEP 3650`
  database, seeds a sixty-day `first_ts`, `ALTER DATABASE … KEEP 30`, and asserts `/klines` and
  `/bars` return `410` with `X-Bar-Retention-Days: 30` for a forty-day-old range, keeps an
  older-than-listing range `200 []`, and proves a writer expecting `KEEP 3650` refuses to start.
  A separate `tdengine_database_duration_allows_one_day_keep` live test creates a one-day KEEP
  database (the scaled `DURATION` path).
  `tdengine_duplicate_now_replaces_rows_while_audit_rows_stay_distinct` confirms a second insert at
  the same microsecond replaces the row (the reason for the audit allocator) while rapidly written
  `bar_state`/`bar_gaps`/`bar_revisions` rows remain four distinct durable rows.
  `tdengine_replica_three_schema_spans_three_dnodes` (gated by `TDENGINE_HA_URL`) creates a fresh
  `REPLICA 3`/`VGROUPS 3` database, asserts three vgroups × three replicas on three dnodes via
  `SHOW VNODES`, and writes/reads a bar; it passed against both a three-dnode Docker cluster and a
  disposable Kubernetes `tdengine-ha` namespace. `tdengine_non_utc_server_keeps_utc_interval_windows`
  (gated by `TDENGINE_TZ_URL`, run against a `TZ=Asia/Shanghai` dnode) proves `INTERVAL(24h)` returns
  one UTC-midnight window while a calendar `INTERVAL(1d)` splits at local midnight.
  `k8s_control_plane/deploy/tdengine-ha.yaml` was repaired from the live failures: set
  `TAOS_FQDN`/`TAOS_FIRST_EP` for every dnode, kept the image's default `/etc/taos` config (the old
  init container erased `taosadapter.toml` and the image entrypoint needs root for `/etc/hosts` and
  timezone), published unready headless endpoints, added the IPv4 `6041→6042` adapter bridge, and
  introduced a retrying `tdengine-ha-bootstrap` Job that creates the two follower mnodes and is
  admitted by the NetworkPolicy. Live K8s evidence: pods `3/3` at `2/2`, bootstrap Job Complete,
  `SHOW DNODES`/`SHOW MNODES` each three ready rows, Service REST reachable through the bridge.
  Verification: `TDENGINE_URL=http://127.0.0.1:16042 TDENGINE_HA_URL=http://127.0.0.1:16063
  TDENGINE_TZ_URL=http://127.0.0.1:16061 cargo test --manifest-path
  market_data_system/Cargo.toml --test history` → 43 passed; the HA and non-UTC tests also passed
  separately against their live endpoints. Docs updated in
  [`docs/HISTORICAL_BARS.md`](./HISTORICAL_BARS.md), [`docs/RUNBOOK.md`](./RUNBOOK.md) and
  `market_data_system/README.md`; working tree only, not committed.

- **2026-12-15 — chart price precision follows the order book tick (market-data full-path review).**
  The Rust market-data path is exact end to end: the engine wire carries 18-scale `Fixed` integers,
  JSON payloads/WS klines/`/fapi` price klines serialize canonical decimal strings, TDengine
  `bars_*`/`price_ticks` use `DECIMAL(38,18)` with `CAST(... AS VARCHAR)` reads and exact
  `to_wire`/`Fixed` arithmetic, and `/klines`/`/bars` emit exact strings. The terminal narrowed
  values to JS `Number` for Lightweight Charts but left series `priceFormat` at the library default
  (precision 2 / minMove 0.01), so the GBP/USD order book's 5-decimal tick (`0.00001`, from
  `TradingSymbol.priceTick`) painted 2-decimal chart labels. `trading_terminal/src/lib/chartPrice.ts`
  now derives `{ precision, minMove }` from `price_tick`/`price_decimals`; `Chart` uses the desk
  `SymbolConfig.price_tick` plus `/md/info` fallback and `OptionsChart` uses the contract
  `priceTick` (underlying line stays 2 decimals). `MarketDataRegistration`/`RegistrationMeta`/
  `GET /info` now carry additive mutable `price_decimals`/`price_tick` (rendered from
  `TradingSymbol`/`OptionSeries`; validation checks 0..=18/positive tick), the market-data test
  page applies the same format with observed-price fallback for static `--symbol`, and docs cover
  the wire/history precision contract. The terminal also hardened the target-phase merge against a
  null/malformed `/demo/api/target-phases` payload (found while rolling the new bundle). Tests:
  terminal `chartPrice.test.ts` + `npm test`/`tsc`/`build`; market_data_system fmt/clippy/tests
  (including `/info` precision metadata and validation); k8s_control_plane fmt/clippy/`--locked`
  tests (registration render assertions); `scripts/check-docs.py` and `git diff --check`. Live
  quickstart rolled `quick-terminal` to `matchengine-trading-terminal:0.0.39`; the GBP/USD canvas
  price-axis labels capture `1.25000`/`1.25200`/`1.25400` (5 decimals, matching the order book's
  `0.00001` tick) instead of the old 2-decimal labels.

- **2026-12-15 — one precision contract for every trading-symbol display (order-book size fix).**
  The GBP/USD ladder showed `3.9699999999999998` because `OrderBook.aggregate` and
  `withCumulative` converted feed strings through `Number`; spread/mid and the tape, orders,
  positions and perp stats also hardcoded 2/4/6/8 decimals. `trading_terminal/src/lib/symbolFormat.ts`
  now derives price (`price_tick`/`price_decimals`, observed-digit fallback for static symbols),
  base quantity (`base_lot`/base asset decimals) and quote decimals from the desk `SymbolConfig`
  or `/md/info`; `decimal.ts` adds exact signed add/subtract, midpoint, step floor/round and
  fixed-decimal rendering over `BigInt`. The order book aggregates and sums exactly, renders
  prices at tick precision and sizes/totals at lot precision; Header, Trades, OrdersPanel
  (orders/stops/conditionals/fills/positions/TP-SL), Ticket quote totals and WalletPage positions
  use the same helpers, and the option chain premiums/strikes, ticket mark/last/quotes, book/tape
  and bottom positions/orders/settlements/transfers use `displayForOptionContract(contract)`
  (price tick, contract qty step, USD quote decimals) instead of hardcoded 2/4 decimals.
  `MarketDataRegistration`/`RegistrationMeta`/`GET /info` add additive mutable
  `quantity_decimals`/`quantity_step` (rendered from `TradingSymbol.baseLot`/`OptionSeries.qtyStep`,
  validated 0..=18/positive); the market-data test page formats book/BBO/tape from the same
  metadata with observed-digit fallback and exact spread/mid arithmetic. Tests: terminal
  `symbolFormat.test.ts` (`formatQuantity("3.9699999999999998","0.01") === "3.97"`, 5-decimal
  price/bucket/mid cases including the odd-sum midpoint `midDecimalStrings("1.25272","1.25473")`,
  contract `0.0001` tick and `1` qty step) plus `npm test`/`tsc`/`build`; market_data_system
  fmt/clippy/tests (discovery validation and `/info` metadata); k8s_control_plane fmt/clippy/tests
  (registration render assertions); `scripts/check-docs.py` and `git diff --check`. Live
  quickstart rolled `quick-terminal` to `matchengine-trading-terminal:0.0.45` (bundle
  `assets/index-CAOfuX7k.js`): the GBP/USD book renders 5-decimal prices (`1.25657`/`1.25268`),
  2-decimal sizes and cumulative totals, spread `0.00201` and mid `1.25369` (the first live check
  caught an odd-sum midpoint bug that was fixed), the tape shows 5-decimal prices and
  2-decimal trimmed quantities with no `999999` artifacts, the `0.01` precision selector
  aggregates exact size sums, and the options page renders contract-precision 2-decimal
  premiums/mark/strikes (`45.15`/`1.45`/`590.00`) with no console errors. Working tree only, not
  committed.

- **2026-12-15 — historical engine-sequence resolution during perp fill ingestion (close-only
  race fix).** Fast amends plus simulator fills hit `UnknownSequence` → `target_closed`: the
  dispatcher committed `BindPerpOrder` for the amended sequence and `bind_order` removed the old
  sequence from `sequence_orders` before the ingestor consumed an earlier fill on that old
  sequence; `ApplyPerpEvents`/`ApplyPerpPostings` then rejected the page and the ingestor latched
  the target close-only after the 5 s grace. `PerpState::resolve_sequence` now resolves current
  sequences first and falls back to the retained replicated `RouterBinding` log (1,000,000 entries
  vs the default 262,144-event engine window), and event/posting ingestion uses it for fills,
  lifecycle and amend lookups. `record_binding` skips duplicate identical bindings, `bind_order`
  preserves `PartiallyFilled`, and late fills that resolve to an order the dispatcher already
  settled (e.g. `CancelPerpOrder` from a cancel/order-not-found response) apply volume/position
  without reopening it, re-index `terminal_orders`, skip the already-released reduce-only
  reservation, and become `Filled` if they complete it; lifecycle events for terminal/pruned
  orders are idempotent no-ops and the `Amended` event on a terminal order still records the new
  sequence binding. `CancelPerpIntent` after an acknowledged amend no longer confirms the new
  terms early (which could lose a fill ordered before the `Amended` event); it keeps
  `pending_amend`, and the dispatcher cancel request uses `pending_amend.new_price` with the
  bound sequence until the ingestor's `Amended` event confirms. `ApplyPerpEvents` unbound-retry
  behavior is unchanged for genuinely unknown sequences. Wire/snapshot versions are unchanged
  (no new snapshot fields). Tests: new state regressions
  `fill_on_superseded_sequence_applies_before_amend_confirms`,
  `cross_cell_postings_resolve_a_superseded_sequence`,
  `late_fills_after_an_early_cancel_settlement_apply_without_reopening`, updated
  `cancel_supersedes_a_dispatched_amend_until_the_amended_event_confirms`, plus the dispatcher
  `a_cancel_request_uses_the_pending_amended_price`; perp_ledger fmt/clippy, full lib+integration
  suite (146 lib tests + perp_pipeline/e2e/HA/router/status) and order_system full suite pass.
  Live quickstart rolled the perp-ledger StatefulSet plus dispatcher/ingestor/bridge (CR image
  update) and the static mark/funding/liquidator Deployments to `matchengine-perp-ledger:0.0.36`;
  the ingestor resumed from cursor `38119:0`, target 1 remains `close_only: false` under continued
  live amends/fills, and no `UnknownSequence`/close-only transition appears after the roll.
  Working tree only, not committed.

- **2026-12-15 — terminal Fills & events not updating (perp binding JSON panic).** The desktop
  terminal's Fills & events panel stayed frozen for user 1/user 2 while trades were visible on the
  public tape. Root cause: the order-system private event hub resolves each engine sequence to its
  order owner via `PerpEnforcement::order_for_sequence`, which falls back to the replicated
  `binding:<target>:<sequence>` read key for superseded/terminal sequences; `perp_ledger`'s JSON
  Read handler serialized `RouterBinding` through `serde_json::json!` with a full-width `u128`
  `order_id`, which panics with `number out of range` (resetting the stream), and `stream_order`
  swallowed the error. The `binding`, `bindings` and `bindings_page` read keys now return JSON-safe
  `RouterBindingView`/`BindingPageView` records with `order_id` as a decimal string, `outbox` uses
  `OutboxRecordView`, and `PerpLedgerClient::binding`/`bindings_since`/`binding_page` decode the
  views back to `u128`; the BFF also retries a perp sequence lookup briefly so an engine event that
  becomes visible just before `BindPerpOrder` commits still resolves its owner. Fills & events and
  normalized order/account pushes now reach both maker and taker users, and fresh sockets hydrate
  recent user events. Tests: `perp_e2e` asserts stringified binding/outbox reads and client
  round-trips; `perp_ledger` full tests (146 lib + integration), `order_system` full tests, fmt and
  clippy pass. Working tree only, not committed.

- **2026-12-15 — trader and technical-operator review follow-ups opened (#60/#61).** Two live review
  documents were produced: the 2026-12-15 terminal QA review (20 `TERM-*` findings covering spot
  gate/phase, options `stale_risk`, user-switch/pending-order/ticket state races, wallet spot
  balances, fills history, notifications, perp/options UX, layout and accessibility; the review
  doc was removed after every finding closed) and
  [`docs/CONTROL_PLANE_OPERATOR_REVIEW.md`](./CONTROL_PLANE_OPERATOR_REVIEW.md) (18 `OPS-*`
  findings covering auth/RBAC/TLS, simulated leader/console targets, console proxy URL rewrite,
  reserved supervisor shard materialization/PVC cleanup, market-data quarantine visibility,
  durable audit, backup/DR visibility, destructive guards, live plan/diff, GUI lifecycle
  completeness, API/error/concurrency and accessibility; now an open-items reference). Every
  finding is mapped into #60/#61 in the Round-sized work breakdown and ranked in the authoritative
  queue, and no application code was changed by the reviews. The
  review subagents' temporary live test resources/transfers were cleaned up.

- **2026-12-15 — options ledger audit #58 complete (#58g/#58h).** `positions_page` and
  `positions_by_contract` now return `OptionPositionPage`: page-level `contracts` and `marks` maps
  plus flat `Position` rows, so a 512-row risk page clones each contract spec once rather than per
  row; the risk-close worker, `OptionLedgerClient`, status console/JS and tests are migrated
  (`OptionPositionView` remains for single-position and user-state/overview reads). Removed the
  unused `OptionPositionRisk`, `api.rs` decode helpers, `dispatch.rs::target_map`,
  `ingest.rs::parse_target` and worker target `live_revision` field; serialized fields stay.
  Options ledger fmt/clippy/full locked test suite (85 lib + integration) and order_system tests
  pass. Working tree only, not committed.

- **2026-12-15 — terminal desk state is event-driven (no regular or per-event REST state poll) and
  ledger UI terms hidden.** Removed the `/demo/api/state` 30 s reconcile, disconnected 5 s fallback
  and per-event debounced snapshot reader from `useDesk`; the state snapshot is now fetched only on
  mount/target change, after own writes and on a real private-socket reconnect (initial-load failure
  uses bounded exponential retry until first state). `patchDeskStateOrder` patches normalized
  order/account frames locally and keeps a resting order on a rejected amend/cancel. The 5 s
  `target-phases` refresh is now options-view-only, so spot/perp tabs make no periodic state or
  phase REST requests while the public/private WebSockets drive books, trades, orders, fills and
  balances. Removed user-visible ledger-service terminology from the terminal (BFF-only UI) and
  removed direct ledger-console ingress links from the manager UI so consoles are reached only
  through the manager proxy. Verified live on quickstart `quick-terminal`
  `matchengine-trading-terminal:0.0.48`: one initial `/demo/api/state` pair (mount/target setup),
  zero further state or target-phase requests over 10 s of active perp trades/amends, no visible
  ledger terms, and Fills & events updating. Terminal tests/tsc/build and k8s-control-plane tests/
  clippy/fmt pass. Working tree only, not committed.

- **2026-12-15 — spot and options ledger amend/fill/cancel race audit and fixes.** The same
  `UnknownSequence` → `target_closed` race found in the perpetual ledger existed in both spot and
  options ledgers: the dispatcher/BFF confirmed and bound an amended sequence from the engine write
  response before the ingestor applied an earlier fill on the old sequence, and spot
  `settle_fill` also rejected fills while `AmendPending`. Spot: appended
  `LedgerCommand::AckAmendDispatch` (wire envelope still 6, snapshot still 7) so an accepted amend
  only closes the outbox record; the ordered engine `Amended` event confirms the pending terms and
  binds the new sequence, while a fill ordered earlier settles against the old terms. `ConfirmAmend`
  reconciles the actual hold to the amended target (including a top-up after a pre-amend fill
  consumed part of the old hold) and sets `volume = filled_volume + new_volume`; a cancel leaves a
  dispatched/claimed pending amend in place (only an undispatched amend is rejected and its delta
  released), and the dispatcher defers the cancel until the `Amended` event confirms the new
  identity; fills no longer fail with `amend_pending`. The inline BFF spot amend now submits only
  `AckAmendDispatch` and waits for the ingestor's confirmation. Options: dispatcher amend success
  only appends the existing `AckAmendDispatch` (no `BindOptionOrder`/early confirm), so the old
  sequence remains in the derived `sequence_orders` index across snapshot rebuilds until the
  ingestor's `Amended` event confirms `volume = filled_volume + new_volume`, reconciles the hold and
  binds the new sequence; `AmendOptionIntent` treats `new_volume` as new open volume and accepts a
  value below `filled_volume`; cancels wait while an amend may be dispatched (an unclaimed one is
  rejected first); late fills after an early dispatcher `CancelOptionOrder` no longer reopen a
  cancelled order or double-decrement reduce-only reservations, and short margin falls back to
  available collateral when the dispatcher already released the hold. Tests: spot state/ingest/
  dispatcher regressions (`fill_during_pending_amend_applies_old_terms`,
  `fill_during_pending_amend_ingests_old_terms_and_advances`,
  `fill_before_amend_event_settles_old_terms_then_rebinds_after_ack`,
  `same_sequence_amend_with_earlier_fill_keeps_new_open_volume`,
  `cancel_after_dispatched_amend_waits_for_amended_event_then_cancels_new_identity`), options state
  regressions (`amend_with_partial_fill_before_event_keeps_new_open_volume`,
  `late_fill_after_early_cancel_settlement_does_not_resurrect_and_takes_margin`,
  `cancel_waits_for_amended_event_then_terminates_the_new_sequence`,
  `cancel_before_amend_dispatch_releases_delta_and_queues_cancel`,
  `snapshot_preserves_old_sequence_until_the_amended_event_confirms`) plus the order-system
  ledger-order-entry test now runs a real ingestor. `ledger`, `options_ledger` and `order_system`
  full suites, fmt and clippy pass. Spot's appended command variant needs workers off, every voter
  upgraded, then workers started; options has no wire/snapshot change. Working tree only, not
  committed.

- **2026-12-15 — per-cell read budgets and bounded perp read pages (#46g P2 complete).**
  `perp_ledger/src/read_budget.rs` adds a per-cell weighted read admission budget: every read RPC
  (`GetAccount`/`GetUserState`/`GetOrder`/`GetOrderBySequence`/`GetCursor`/`Read`/`PendingOutbox`
  and each `AwaitPending` preview scan) acquires a permit charged by its bounded page (`1 +
  ceil(limit / 64)` units, point reads 1) against `--max-inflight-reads` (default 256),
  `--max-inflight-read-units` (default 4096) and `--read-units-per-sec` (default 100000; each 0
  disables rejection), returning `RESOURCE_EXHAUSTED` with `retry-after-ms` over budget. The
  status listener exposes `perp_read_budget_{requests_limit,units_limit,units_per_sec,
  inflight_reads,peak_reads,inflight_units,peak_units,window_units,admitted,rejected}` and the
  console summary includes the snapshot; the order-system BFF maps exhaustion to `429
  perp_read_budget`; `PerpLedgerService.spec.readBudget` renders the three flags and
  `PerpLedgerReadBudgetSaturated` alerts on sustained rejects. Read pages were made budgeted:
  `bindings_page` binary-seeks the retained binding log, `triggerable` falls back to a lazy
  bounded trigger-key page when a mark crosses more than the exact scan allowance, bridge
  complete/failed/all pages merge creation-ordered derived indexes, and console position/order
  pages read the derived `(user, instrument)` and `(created_seq, order_id)` indexes; derived
  indexes validate and rebuild on snapshot load. Tests: read-budget unit tests (request/unit/rate
  limits, permit release, zero limits), `tests/status.rs` integration (point read admitted,
  4096-row page and aggregate read rejected with `RESOURCE_EXHAUSTED`, `/metrics` + console
  summary counters), state bounded-page/reload and 520-crossed-conditional tests, and
  `cargo bench --bench read_budget`. Full perp fmt/clippy/test and control-plane/order-system
  checks pass.

- **2026-12-15 — #18a local soak source/read-deadline and #18b B7/B8 follow-ups (complete).**
  `ws_soak` local mode now seeds a valid depth snapshot and emits every subscribed public stream
  kind (`bookTicker`, `trade`, `depth@100ms`, `kline_1s`) instead of BBO only, with `--payload
  mixed|bookTicker|trade|kline|depth-update|depth-snapshot|combined`, `--snapshot-levels`,
  `--slow-fraction`, `--slow-pause-ms` and `--read-deadline-ms`. The producer runs until shutdown
  (no source-ended stalls), client loops use a periodic read wake-up, the `slow` phase injects
  pauses only in that phase, records close `1013` correctly and reconnects closed clients for a
  resync snapshot, and local `--payload combined` drives `/stream?streams=...`. The soak wrapper
  exposes the matching environment switches and validates local `source_losses`/decode/identity/
  stream-mismatch counters. Evidence: local 64×16 mixed five-phase run (`steady 344,209` frames,
  all four kinds delivered, zero errors/gaps/source losses; slow 16×`1013`; reconnect 64);
  4,096 × 4 mixed aggregate 702,258 frames at 200/s with 16,384 subscriptions, zero rejects/
  errors/gaps/`1013`, max frame 12,289 B; B7 4,096 × 4 200-level depth snapshots 99,646 frames
  (combined 99,153 frames, max 12,329 B) with zero errors/gaps/`1013`; B8 32 × 4 slow depth
  consumers at 64 KiB cap → 8 `1013` closes (all slow clients), 8 reconnects with fresh
  snapshots, healthy peers contiguous and zero errors. Recorded in
  [`PERFORMANCE.md`](./PERFORMANCE.md#local-soak-and-18b-large-frameslow-consumer-follow-ups-18a-2026-12-15)
  and `MARKET_DATA_SOAK_DESIGN.md` §5.1. Verification: `market_data_system` fmt, Clippy,
  `cargo test` (41 WebSocket tests) and the release `ws_soak` runs above.
- **2026-12-15 — options rejected-event orphan fix (live quickstart).** An options order could stay
  resting in the engine while the ledger marked it terminal and released its hold. The engine's
  rejected amend event (`amend_would_cross`, seen live on sequence 194 for `QQQ-261216-625-C`)
  carries the existing resting sequence while leaving the original order live; the ingestor's
  `ApplyOptionEvents` `Rejected` branch terminated that order as `Rejected` (and skipped the user
  event only if terminal), while the dispatcher's `RejectAmend` is the correct settlement. This
  left 82 owner-1 resting engine orders across 45 live targets in the engine books with
  `open orders 0` in the options table (ledger holds 0). The ingestor now skips `Rejected` events (place rejections are
  handled by `RejectOptionOrder`, cancel misses by `CancelOptionOrder`, amend rejections by
  `RejectAmend`); `emit_command_events` does not emit an order-change event for them.
  `options-cli cancel-engine-order` cancels an orphan order over gRPC for `httpWrites: false`
  recovery. Regression tests: `options_pipeline` drives a real engine through a clean reprice then
  a crossing amend rejection and asserts the order stays `Open` at its confirmed price with its
  hold intact; `state::rejected_event_does_not_terminate_the_resting_order` covers the ledger
  event path. Live stale engine orders were cancelled after rolling the fixed options-ledger image.
- **2026-12-15 — #53f Billboard consumer consistency (complete).** Closed the six consumer gaps
  from `docs/options/OPTIONS_LEDGER_AUDIT.md`: (1) options `MarketDataRegistration.spec.family` is
  now the expiry-scoped `option_family` (`QQQ-261225`), matching `LiveContract` and target files;
  (2) `billboard.rs::spot_feed` passes the deployment slot to `contract_feed`, so nonzero
  supervisor slots name the right per-slot NATS prefix/stream base; (3) `render.rs` populates
  `engineMembers` for supervisor options BFF targets from the shard replicas and pod-headless slot
  addresses, matching `LiveContract.engine.members`; (4) the BFF and terminal share the risk-phase
  set (`""`, `trading`, `listed`, `ready`, `feed_pending`) via `riskPhaseAllowed`, and the new
  compact `GET /demo/api/target-phases` route is polled every 5 s by `useDesk` while the options
  view keeps the desk poll suspended (pure `mergeTargetPhases` updates only
  `phase`/`chain_revision`/`group` and keeps the chain snapshot); (5) `status.history_ready`,
  `status.risk`, `status.ledger_applied_seq` and spot/perp `spec.ledger` are documented as
  explicitly reserved in `model.rs` and `docs/CONTRACT_BILLBOARD.md`, with no direct `LiveContract`
  watcher; (6) `contract_hash` is the projection's terms-change gate in
  `billboard.rs::spec_changed`, while non-term metadata still patches the spec. Tests:
  `k8s_control_plane` quickstart adds expiry-scoped registration, supervisor slot feed,
  supervisor `engineMembers` and terms/placement hash-gate cases; `billboard::tests` pins
  `option_family`; `order_system` covers compact target phases serialization; terminal
  `options.test.ts`/`targetPhases.test.ts` cover the phase set and merge. Verification:
  `k8s_control_plane` fmt/clippy/`cargo test --locked`, `order_system` fmt/clippy/
  `cargo test --locked`, terminal `npm run check`/`npm test`/`npm run build`,
  `scripts/check-docs.py` and `git diff --check`.
- **2026-12-15 — #59 terminal private push and bandwidth (complete), plus cancel supersedes pending
  amend.** Desk and options private sockets share a per-user/global admission limiter with explicit
  `429`/`503` rejection and slow-consumer `1013`; `AssetHub` backoff is adaptive (1→5 s) and wakes
  on match events with `/metrics` gauges; `/demo/api/private/events` shares `EventHub` with tail
  start, `next_after` burst draining and trim resync; 1,000-socket tests cover one watcher/poll per
  target or account with no lost/duplicate burst events. Options private first paint is capped at
  50 recent orders with REST history loaded lazily and a 4,096-byte `OVERVIEW_PATCH` regression test;
  normal dispatch reads use per-contract `GetUserState` + batched `GetOrders` with overview fallback
  only on gap. The match-event watcher emits Binance `executionReport` / `ORDER_TRADE_UPDATE` and
  `ACCOUNT_UPDATE` frames per subscribed user, and the terminal patches orders/positions without a
  `/demo/api/state` read for patched fills/cancels. Perp ledger `cancel_intent` now confirms a
  dispatched pending amend or retires an undispatched one before queueing cancel (spot does the same
  by rejecting the pending amend and releasing its delta), fixing the `cancel <seq>: amend_pending`
  dead-end; perp ledger status console serializes order ids as strings too. Tests: order_system 124,
  perp_ledger 134 lib, ledger 76 lib, options_ledger 78 lib; terminal check/test/build; fmt and
  clippy clean.
- **2026-12-14 — #23 market-data multi-instance parity and `/metrics` runbook (complete).** Added
  `market_data_system/tests/parity.rs`: two service instances receive the same deterministic
  channel frames and must emit identical `trade`, `bookTicker`, `depthSnapshot`, `depthUpdate` and
  `kline` payloads. The test also compares the stable per-symbol `/metrics` fields (`ready`,
  `snapshot_seen`, `source_ready`, `source_generation`, `last_ts_ms`, `event_watermark_ms`,
  `streams`, `subscribers`). `market_data_system/README.md` now documents the `/health` vs `/ready`
  distinction, a jq replica-diff procedure, the per-instance counters that must not be compared,
  and the recovery/diagnosis signals (`source_generation`, gaps/resyncs, gated frames, slow
  consumers, history lag). `docs/MARKET_DATA_PLAN.md` marks U14/FP-X1 complete and records the
  test. No service behavior changed.


- **2026-12-14 — #39b clearing-tier HPA drill (complete).** Added `scripts/ledger-hpa-drill.sh`,
  which raises `LedgerService.spec.workers.ingestorMaxReplicas`, burns CPU in the active ingestor,
  waits for the CPU HPA to scale, verifies exactly one Lease holder and `lease_held=false`
  standbys, runs a spot-sim load plus a deterministic maker/taker cross, checks the ledger cursor
  catches the engine tail, asserts every asset still sums to zero, and restores the original max.
  Live quickstart evidence: ingestor replicas 1 → 3 under CPU load; Lease stayed on one pod with
  two standbys; engine tail advanced 14968:0 → 14996:0; ledger cursor followed; ledger seq
  377534 → 378045; three asset sums stayed zero; `ingestorMaxReplicas` restored 3 → 1 and the HPA
  returned to one replica. The script was syntax-checked and run end-to-end against
  `match-quickstart`; no engine/ledger code changed.


- **2026-12-14 — #47 D4 discovery registry HA (complete).** The remaining discovery slice is
  landed:
  - **JetStream KV registry** for bare metal/non-Kubernetes: `--discovery-nats-kv-url`,
    `--discovery-nats-kv-bucket` and `--discovery-nats-kv-replicas` watch a durable bucket keyed
    `<cell>.<symbol>`. The service reloads every key on reconnect and watches from the captured
    stream revision, coalesces a full-set reconcile for 100 ms, and keeps publishing the existing
    NATS status subject. `market-data-register --nats-url … --nats-kv-bucket …` writes/deletes the
    same key and runs the per-replica gate. The KV mode is exclusive with file/Kubernetes sets.
  - **Generic feed gate quorum**: the operator now probes every `MarketDataService` pod and
    aggregates per-symbol readiness with `discovery.readyQuorum`; static and spot/perp-discovered
    symbols use the same distinct-replica count instead of one Service endpoint. Metrics are summed
    across replicas and the oldest frame age is reported.
  - **Restart/lease soak**: `--history-lease-endpoint` (with token/CA overrides) enables
    out-of-cluster/mock Lease testing. `discovery_multi_replica_restart_hands_over_the_history_lease`
    starts two discovery replicas, proves A holds the per-symbol writer Lease, shuts A down and
    proves B takes over and writes the next bar. The manual
    `multi_replica_discovery_restart_soak` keeps 100 discovered symbols live on replica A while a
    second replica restarts three times; the 1,000-symbol add/remove soak remains.
  - `tests/discovery.rs::nats_kv_registry_restart_and_retire` (manual, `NATS_URL`) writes a key,
    restarts the service, proves the key reloads, deletes it and proves retirement. Live three-pod
    NATS evidence: the KV stream was R3, the service became ready from the live GBP/USD feed, a
    restart reloaded the key, and a KV delete retired the symbol. Tests:
    `market_data_system` fmt/clippy/full suite (including the lease handover), `k8s_control_plane`
    fmt/clippy/`cargo test --locked` (including the generic per-pod feed-gate tests), and the
    manual 100-symbol/three-restart soak.

- **2026-12-14 — #8 multi-node NATS (complete).** `k8s_control_plane/deploy/nats.yaml` and the
  quickstart profile now run a three-pod NATS StatefulSet: a headless route Service, per-pod 1 Gi
  PVCs, JetStream with a shared domain, routes to `nats-0/1/2`, a `minAvailable: 2` PDB, a startup
  DNS gate and startup/readiness/liveness probes. The `nats` ClusterIP stays the client endpoint, so engines, market
  data and the BFF reconnect across a pod loss. `scripts/nats-ha-drill.sh` (with
  `scripts/nats_ha_probe.py`, a dependency-free NATS protocol probe) creates an R3 stream, retains
  a message, deletes the pod hosting the stream leader, waits for the replacement and verifies the
  message plus Core publish/subscribe through a surviving witness. Live quickstart evidence:
  3/3 ready with zero restarts, and the drill passed against the live cluster
  (`stream leader nats-2 -> nats-0` after pod deletion). Deleting every original NATS pod in
  sequence kept `quickstart-marketdata` Ready for all symbols; its `source_generation` advanced
  (9 -> 10) and `snapshot_seen`/`ready` stayed true. The operator acceptance `nats` phase now
  requires three NATS replicas, restarts every original NATS pod once and re-checks market-data
  readiness and snapshot recovery. TLS/credentials/NKey remain #1a; an external load balancer or
  multi-address client URL is deployment plumbing, not a lab requirement. Tests: the
  `k8s_control_plane` quickstart manifest assertions, fmt/clippy/`cargo test --locked`, and
  `scripts/check-docs.py`.

- **2026-12-14 — options shard names use `<target>-<expiry-date>`.** `per_expiry_shard_name` no
  longer inserts the underlying between the placement target and the expiry suffix. Generated
  date shards are `quick-options-261214` (the same convention as the legacy and static chain)
  instead of `quick-options-qqq-261214`; `placement.templateShard` still names the clone template,
  and existing date shards are reused by name. Updated the quickstart `SymbolShard`/`shardRef`
  names to `quick-options-261225`, the unit/quickstart tests, and the README/README_CN/options
  docs. The namespace is empty, so the catalog name change needs no workload migration.
  A clean quickstart deploy also exposed the live-index anchor bootstrap cycle: the pricer is
  created by the same `OptionLedgerService` render, but its missing mark used to mark the service
  Failed before the render could create the pricer. The operator now defers chain materialization
  with a warning and retries on the next reconcile, so the base ledger/pricer render first. The
  clean deploy still does not reach `OptionLedgerService Ready`: the engine reports
  `snapshots` incrementing while `frames` stays `0` (`/read marketdata_status` on the leader), so
  the market-data service never advances `source_ready` and the chain stays `Progressing`. The
  terminal (`http://127.0.0.1:8080`) and control plane (`http://127.0.0.1:8099`) are reachable;
  the NATS snapshot/frame processor path needs a follow-up.

- **2026-12-14 — #21 documentation synchronization and generated-doc gate.** Reconciled the CRD
  count to **17 manifests** (15 desired-state kinds + operator-written `LiveContract` +
  auxiliary `MarketDataRegistration`) across `README.md`/`README_CN.md`, `AGENTS.md`,
  the control-plane docs and both runbooks; corrected the stateless `OrderSystem` layout
  (one Deployment/Service/PDB/HPA, per-shard aliases are capacity metadata), the typed `503`
  leader redirect and shared `client_order_id`/`client_request_id` dedupe, the TDengine
  PVC/schema/finality text, the Prometheus `--web.enable-lifecycle` flag, wire v7/snapshot v11
  and the `MARKET_DATA_PLAN` U7/U16 status and version drift. Added `scripts/check-docs.py` to
  the CI `check` job: it derives CRD totals/kinds, engine/spot/perp/options wire and snapshot
  versions, the EN/CN version badges and the Actix BFF route list, and fails when the docs drift
  from them; the paired `README_CN.md`/runbook statements and BFF target metadata (`phase`,
  `chain_revision`, `group`) are covered as well. The live `lab-s5` rollout then exposed a
  `feed_pending`/close-only confusion in the BFF phase gate: a target whose market-data feed is
  idle but whose engine/ledger are live was rejected with `options_contract_not_trading`. The gate
  now blocks only the risk-terminal phases (`close_only`/`settling`/`expired`/`settled`/
  `delisted`), with a regression test; the `lab-s5b` order-system image was rolled and a live
  1-contract buy/cancel smoke passed. The quickstart cell now runs `lab-s5` for the
  manager/operator, market-data, options-ledger/worker/pricer and terminal images, and `lab-s5b`
  for the order BFF.

- **2026-12-14 — #54-S5 live multi-expiry rotation, failure and rollback drills.** Added
  `scripts/options-expiry-rotation-drills.sh` and ran it against the live quickstart cell. The
  invalid-rotation phase set strike spacing to `0`, raised `liveExpiries`, proved the manager plan
  reported `invalid_strike_spacing`, left the chain at 4 expiries, kept every existing expiry
  ready and 18 pre-existing pods at their UID/restart count, then restored the spec. The add phase
  raised `liveExpiries` 3 -> 4, materialized `qqq-261217` (42 contracts, shard
  `quick-options-qqq-261217`), reached 42/42 ready, grew the BFF target catalog 4 -> 5 expiries and
  kept all pre-existing pods un-restarted. The rollback phase removed the added date's bindings and
  generated CRs/shard (`qqq-261217`), restored `liveExpiries` to 3, returned the chain and BFF to
  4 expiries, removed the date's pods and kept the existing dates ready. The repeated
  add/rollback cycles also exercised a retired-discovery edge: rapidly removing and re-adding the
  same date IDs required a market-data restart to clear the stale retired identity before the final
  clean run. The combined `all` phase (`failure -> add -> rollback -> status`) then passed live:
  42/42 for the new date, 4 -> 5 -> 4 BFF expiries, zero pre-existing pod restarts and all existing
  dates ready at the end. Checks: shell syntax, `git diff --check` and the pin gate pass.
- **2026-12-14 — #54-S4 options family-shard readiness/add/remove/roll drills.** Added
  `scripts/options-supervisor-drills.sh` and ran it against the live quickstart 3-pod
  `quick-options-261214` family shard (42 contracts per pod). Readiness verified two sample
  contracts with one child per pod, 3/3 reachable voters, a leader and a ready `LiveContract`.
  The add phase created a temporary contract (`qqq-261214-999-c`, slot 42), proved the child
  started on all three pods, its group elected/held 3/3 voters, the existing contracts stayed
  quorate and the BFF target file hot-added it. Remove/drain proved the child disappeared from all
  pods, the process count returned 43 -> 42, the BFF target dropped it and existing contracts
  stayed ready. The roll phase replaced pods 2, 1 and 0 in turn; every sample kept a leader and
  >=2 reachable voters while the victim was down, then returned to 3/3 and ready before the next
  pod. The drill exposed a real bug: removing a discovered symbol stopped its feed task and the
  critical-task guard failed the whole market-data process (the add had restarted the service and
  made every symbol `feed_pending` for ~10 minutes). `TaskGuard::disarm` now marks a per-symbol
  stop as a controlled drain, so a contract add/remove no longer restarts market data; the live
  rerun passed with `restartCount=0`. The lab quickstart `MarketDataService` was temporarily
  pointed at the local `matchengine-marketdata:s4tasks2` image for the rerun. Checks:
  `scripts/options-supervisor-drills.sh add|remove|roll` all passed live; market-data task/feed
  tests plus fmt/clippy.
- **2026-12-14 — #53d settlement, close-only gates, tombstones and revision recovery.** The options
  ledger console summary now exposes its immutable `ExpirySettlement` records; the operator parses
  them into `LiveContract.status.settlement` (price, timestamp, epoch, parsed source labels, quorum
  bps, evidence and ledger sequence). Once a settlement or tombstone exists the projection keeps
  the first record and reports a settlement mismatch instead of replacing it. Delisted contracts
  carry `status.tombstone` with the listing retention window; orphaned read models are tombstoned
  and deleted after that window, leaving ledger settlement history untouched. `amend_intent` now
  applies the same close-only/settling and last-trade gate as a new placement, and the BFF rejects
  non-reduce-only placements from a close-only target before the ledger call. Market-data discovery
  ignores a lower chain revision or a phase regression at the same revision; the BFF, dispatcher and
  ingestor reject a reverted `catalogRevision`. Checks: k8s-control-plane (353 tests), market-data
  (141 lib + suites), options-ledger (71 tests), order-system (115 tests) fmt/clippy/full test
  passes, plus the terminal typecheck/build from the #53c slice.
- **2026-12-14 — #53c group/chain revision and phase projection.** `OptionChainExpiry` now carries
  a per-family `revision` that increments only when that family's contract set, readiness or phase
  changes; `LiveContract.status.group` duplicates the compact family projection (phase, close-only,
  revision, contract/ready counts) on each option contract. The reloadable `<cell>-targets` and
  `<system>-options-targets` files add a `groups` array and per-target `group`/phase/revision, and
  the dispatcher skips a reload when only the annotation changed. Market-data registrations now
  carry `chain_revision` and the LiveContract phase; `phase`/`chain_revision` are mutable within a
  generation, so a ledger close-only/settling transition re-announces without a retire or feed
  restart and reaches `!optionSymbol`, `/discovery/status` and `/info`. The BFF forwards phase/group/
  revision to the terminal; the chain snapshot re-seeds only when the family revision or structure
  changes, and a close-only/settling banner disables new risk while reduce-only stays available.
  Checks: k8s-control-plane, market-data, options-ledger and order-system fmt/clippy/full tests;
  terminal typecheck/tests.
- **2026-12-14 — #13d Aeron idle watchdog without restart loops.** The source now tracks a 15 s
  activity deadline (`IdleWatchdog`): the first stall sends one `source_stalled` signal and rebuilds
  the subscription/media driver once; if no frame arrives after that attempt, it logs a single
  "still stalled" warning and stops restarting. Any received frame resets the episode, so a later
  stall is eligible for one new restart. The stalled signal enters the #13c generation gate and
  requests a snapshot; `/metrics` exposes `source_watchdog_trips`. New unit tests pin one restart per
  episode and no restart before a frame. Checks: market-data fmt, Clippy and all tests, plus the
  Aeron-feature watchdog tests.

- **2026-12-14 — #13c readiness-gated market-data generations.** `SharedState` now carries a
  `source_generation` and `source_ready`; readiness requires a snapshot for the current generation.
  A transport loss/restart, source `Reconnect`, decode/loss signal, `GAP`, or newer engine Raft
  epoch invalidates the generation and holds every non-snapshot frame (trades, BBO, bars,
  heartbeats/status) until a snapshot covers the observed frontier. Held frames still advance the
  frontier, so a delayed pre-loss snapshot is rejected; a RESET snapshot from a newer epoch clears
  the old sequence boundary, while a same-epoch RESET from before a loss remains bound by it.
  Frames from an older engine epoch are discarded. A benign `Reconnected` after a successful
  resync is liveness-only (the preceding `Reconnect` owns invalidation) and does not re-gate
  history. `/discovery/status` exposes `source_generation`/`source_ready` and `/metrics` adds
  `source_generations`/`source_gated_frames`/`source_stale_frames`. New feed tests cover startup
  gating, reconnect gating, old-epoch drops and fresh RESET acceptance; the history/WS harnesses
  now start each synthetic source with a generation snapshot. Checks: market-data fmt, Clippy and
  all tests (138 lib, 37 history, 41 WS, discovery/status/other suites) pass.

- **2026-12-14 — #14a manager request correlation IDs.** The manager middleware accepts a
  bounded `X-Request-ID` (or `X-Correlation-ID`), generates a `req-<32 hex>` ID when absent or
  malformed, inserts it into the inbound headers so the engine/ledger console proxies forward it,
  and echoes it on every response including 4xx/5xx and the cross-origin 403. Structured
  `manager request` logs carry request ID, method, path, status and latency; health-success logs
  stay at debug. `ApiError` envelopes include `requestId`; audit entries store `requestId`
  (`system` outside an HTTP request) and the GUI shows a short ID on each audit row and appends the
  ID to error toasts. Live check: a 400 `backup_status_query` returned `x-request-id:
  trace-curl-1` and `"requestId":"trace-curl-1"`; an ID-less health request returned a generated
  `req-…`. Checks: control-plane clippy, 351 lib tests and the integration suites pass.

- **2026-12-13 — #7a supply-chain pins, advisory scan and SPDX SBOM.** Every GitHub Action in
  `.github/workflows/` is pinned to a 40-hex commit SHA (checkout v5 `fbc6f399`, rust-toolchain
  stable/nightly/1.89 `e3de266d`/`433b3478`/`e7034d06`, rust-cache v2 `d1527c8f`, upload-artifact v4
  `ea165f8d`), with explicit `toolchain:` inputs so a SHA pin still selects the intended release.
  Every workflow now grants only `contents: read`, and all Dockerfile base images carry manifest
  digests (`rust:1.93-bookworm`, `debian:bookworm-slim`, `node:22-alpine`, and
  `nginx-unprivileged:1.27-alpine`; the terminal base moved to `ghcr.io` for digest-retrievable
  pulls). `scripts/check-pins.py` enforces the SHA/digest/permissions rules and runs in the main CI
  `check` job. New `.github/workflows/security.yml` runs `cargo audit` over all eight lockfiles
  (including `match_engine/fuzz`) nightly/on lockfile changes and publishes one SPDX 2.3 SBOM per
  lockfile with `cargo sbom` as a 90-day artifact. Cargo-graph cleanup removed both open RustSec
  vulnerabilities without an ignore: `actix-web` now disables its default `http2` and `cookies`
  features (`h2 0.3`/`cookie 0.16` leave the lockfiles; gRPC keeps `h2 0.4`), and `kube` is built
  rustls-only so its `openssl-tls` backend is not enabled. RUSTSEC-2026-0600 remains as a
  documented ignore in `k8s_control_plane/.cargo/audit.toml` for kube 5.0 (the 5.2+ fix needs Rust 1.95, above the 1.89 MSRV); the
  advisory job asserts every other lockfile is clean. Checks: all eight lockfile audits exit 0,
  `cargo check --locked`/clippy/test for engine, order system, control plane, spot/perp/options
  ledgers and market data, plus the Rust 1.89 MSRV check. The pin gate reports 5 workflows and 11
  Dockerfiles clean.

- **2026-12-13 — terminal socket singleton: one private desk stream plus one public feed.**
  After spot→perp→options the page could show separate assets and event sockets for several
  products. The desk now uses one BFF `/demo/api/private/stream?target=…&user_id=…` socket that
  multiplexes `{type:"assets"}`, `{type:"events"}` and `{type:"resync"}` frames (one task for the
  one-second balance read, one for the engine long-poll). `usePrivateFeed` replaces the separate
  assets/events hooks, so a target switch closes the old socket and opens exactly one new desk
  socket. The wallet reuses the desk socket when its perp target matches the active market. On the
  options view the desk socket is closed and the Binance-style `/private/stream` listen-key socket
  is the only private connection; leaving options closes it and reopens the desk socket. Live
  instrumented switch spot→perp→options→wallet→spot: at each stable view exactly **1** private
  socket (perp desk stream → options listen-key stream → wallet perp assets → spot desk stream),
  with no perp or gbpusd assets/events sockets left behind, plus one public `/md/ws`. The options
  stream remains a distinct protocol, but the private sockets are mutually exclusive. The desk and
  public base feeds are also suspended on wallet/options views, so a hidden view does not keep
  streaming.
  A cross-browser-tab `LiveTabProvider` is now a **lease**, not a one-shot broadcast: a tab writes
  `{id, at}` to localStorage, reads it back, and stays live only when it sees its own claim; a 2 s
  heartbeat refreshes the lease and notices a newer claim, and a claim older than 6 s can be taken
  over (a crashed tab cannot strand the terminal). BroadcastChannel and storage events are wake-ups
  for that same check, so a missed message cannot leave two tabs live. Claims are ordered by
  timestamp then tab id. Background tabs release and disconnect both the private and public feeds;
  the options page is inert while not live. Three open Spots/Perpetuals/Options tabs resolve to one
  `data-live-tab=true` tab and one active desk/options private socket.
  The per-switch growth had four causes, all fixed: `MarketFeed`'s close handler unconditionally
  nulled `this.ws` and scheduled a reconnect even when the closing socket had already been replaced
  (stale close → duplicate `/md/ws` per switch); `useOptionsMarket` could open a second global
  `/md/ws` as a fallback instead of using REST until discovery caught up; `useOptionsPrivateStream`
  could open a socket from a stale listen-key fetch after its effect was cleaned up; and
  `close()` on a socket still in CONNECTING can leave Chrome in CLOSING and hold the server
  connection until timeout. `src/lib/socket.ts` now defers that close until `open`, the public feed
  debounces its live-tab disconnect by 250 ms so a handover does not churn the socket, and every
  private hook (desk, wallet assets, options listen key) uses the same close path. The same module
  enforces a page-wide **single private socket**: registering the desk/wallet/options socket closes
  the previous one, a superseded socket does not reconnect, `pagehide`/`hidden` closes it, and
  `data-private-sockets` exposes `1`/`0` for diagnostics. An 11-switch Spots → Perpetuals → Options
  → Wallet soak kept `data-private-sockets="1"` throughout, a 12-switch soak left the live tab with
  exactly one `/md/ws` plus one private socket and non-live tabs with **zero**, and a direct BFF
  probe (open 10 desk sockets and 3 options listen-key sockets, close them) dropped back to one
  established connection, so the server does not leak either. `Chart`/`OptionsChart` now guard every
  post-dispose series/time-scale call (and wrap `remove()`), fixing the `Object is disposed`
  console error during view switches. Checks: order_system 110 tests + fmt/clippy, terminal
  tsc/build and 20 tests. Images: BFF `singlews57v`, terminal `livetab57w13`.
- **2026-12-13 — product-switch WebSocket audit: suspend the inactive product's streams.**
  Instrumented `WebSocket.prototype.send/close` while switching Spots → Perpetuals → Options →
  Perpetuals. Private product sockets closed correctly (spot/perp `/demo/api/private/assets` and
  `/events`; options `/private/stream`), and spot↔perp swapped `/md/ws` subscriptions with matching
  `UNSUBSCRIBE`/`SUBSCRIBE`. The leak was options view: the app-wide `/md/ws` kept the last
  spot/perp symbol's `bookTicker`/`depth`/`trade`/`markPrice`/`kline` streams subscribed alongside
  the option streams. Added `baseActive`/`setBaseActive` to `MarketFeedProvider`; App sets it false
  for the options view, so `syncWanted` removes the spot/perp streams while the same `/md/ws`
  socket carries `optionMarkPrice`, option OI and the contract book/tape. Base book/tape/bars are
  reset and the TDengine history seed is skipped while suspended. Live logs now show
  `UNSUBSCRIBE btcusdt-perp@…` when entering options, option `UNSUBSCRIBE` plus `/private/stream`
  close when leaving, and one `/md/ws` (no `/mdopt`). Also scoped option OI subscriptions to the
  displayed expiry (12-14→12-25 swaps one stream instead of keeping all four) and made a contract
  switch use the target contract id, so it is a clean old-contract `UNSUBSCRIBE`/new-contract
  `SUBSCRIBE` rather than briefly re-subscribing the old contract while its spec request finishes.
  Checks: terminal tsc/build and 16 tests. Image: terminal `wsaudit57u3` (BFF unchanged
  `privsnap57s2`).
- **2026-12-13 — options chart Contract/Underlying tabs use the shared tab style.** The
  `options-view-tabs` buttons had no CSS rule, so the browser rendered raw default buttons
  (`Arial 13.3px`, gray outset border). Grouped `.options-view-tabs` with the existing
  `.options-workspace-tabs` rules: mono 600 10.5px, muted inactive color, accent text/border/tint
  for the active tab, matching the Chain/Chart & book switch. Live computed style: active
  `Contract` is `rgb(240,185,11)` with the accent tint; `Underlying` is `rgb(132,142,156)`.
  Image: terminal `styletabs57t` (BFF unchanged `privsnap57s2`). Checks: terminal build.
- **2026-12-13 — options overview moves to the private SNAPSHOT push.** The terminal still read
  `/options/v1/overview` on private-stream bursts (coalesced to 2 s), which was a 210 KB ledger-wide
  pull per refresh. The BFF now pushes the full `UserOverviewView` as a `SNAPSHOT` frame on connect
  and after user events, coalesced to at most one per user per 2 s by a snapshot task; events only
  mark the user dirty, so a trailing event is still delivered after the interval. The terminal
  applies `SNAPSHOT` directly as its account/position/order source; REST is only the first-paint or
  disconnected fallback (5 s fallback, 30 s reconciliation while disconnected). Live on the exact
  deep link over 12 s: **0** `/options/v1/overview` HTTP calls and **1** `/private/stream` socket;
  a direct socket received `SNAPSHOT` + order/account updates for a placed/cancelled order (539
  frames during the active lab burst). Checks: order_system 110 tests + fmt/clippy, terminal
  tsc/build and 16 tests. Images: BFF `privsnap57s2`, terminal `privsnap57s`.
- **2026-12-13 — options overview is addressed by the selected contract.** The page always called
  `/options/v1/overview?symbol=QQQ-261225-600-C`, the first pricer target in the family, because
  `useOptionsPortfolio` was wired to `source` rather than `selectedTarget`. The overview is
  ledger-wide: `symbol` selects the ledger/cell, and 600C, 640C and 261214-640-C all returned the
  identical 210,868-byte snapshot. The portfolio now uses `selectedTarget` (deep-link contract first,
  then the chain selection), so the deep link above calls
  `symbol=QQQ-261214-640-C`; the mark/chain seed still uses the first pricer source because those
  are cell-scoped. A selection change within the same underlying keeps the visible snapshot while
  the refetch runs, and private-stream bursts are coalesced to at most one overview read per 2 s
  (plus the 30 s reconciliation). Live deep-link check over 12 s: every overview call used
  `QQQ-261214-640-C`, the chain seed remained `QQQ-261225-600-C` (underlying-wide cell selector),
  and the ticket still showed `QQQ-261214-640-C`. Checks: terminal tsc/build and 16 tests. Image:
  terminal `overviewsym57r2` (BFF unchanged `eventspush57q2`).
- **2026-12-13 — match events move from a 700 ms REST cursor poll to a private push socket.** The
  terminal re-issued `/demo/api/events?after_log_index=…&after_ordinal=0&limit=500` every 700 ms
  while the target was idle, repeating the same page. The BFF now serves
  `/demo/api/private/events?target=…&limit=500`: a fresh connection starts at the retained **tail**
  and sends a `resync` frame instead of replaying the whole window, live pages are sent only when
  events exist, and a reconnect cursor outside retention resyncs to the tail. The terminal's
  `usePrivateEvents` hook replaces the poll loop, keeps the last cursor across reconnects, pauses
  with the desk, and clears/sorts/dedupes pages with the same 5,000-event soft cap. `GET
  /demo/api/events` now accepts `wait_ms` (≤1000) and remains the snapshot/fallback read. Live
  evidence: the perp page over 12 s made **0** `/demo/api/events` HTTP calls and opened **1**
  private events socket; a direct socket test received the tail `resync` and then `rested` +
  `cancelled` events for a placed/cancelled order (sequence 51282); the terminal tab showed
  `Fills & events 2` after the same order/cancel. Checks: order_system 110 tests + fmt/clippy,
  terminal tsc/build and 16 tests. Images: BFF `eventspush57q2`, terminal `eventspush57q2`.
- **2026-12-13 — perp assets move from REST polling to a private push socket.** The perp desk polled
  `/demo/api/assets?target=btcusdt-perp&user_id=1` once per second and the Wallet page polled it
  every three seconds. The BFF now serves a same-origin
  `/demo/api/private/assets?target=…&user_id=…` WebSocket: it sends the `AssetsState` snapshot on
  connect and then only when the balance changes (one server-side read per second; the perp target
  reuses the existing one-second `GetUserState` cache). The terminal uses a new `usePrivateAssets`
  hook with reconnect/backoff, visibility pause/resume and a REST fallback after a 2 s handshake
  grace; `useDesk` and `useWallet` stop polling perp assets while the socket is healthy. Live on
  the perp page over 10 s: **0** `/demo/api/assets` requests and **1** private socket; on the
  Wallet page the perp `/assets` request is **0** while the pushed collateral still displays
  (`93,853.846758 USDT` free). A direct socket test received the initial snapshot and subsequent
  balance deltas. Spot/options wallet cards still poll `/demo/api/assets` (next slice if wanted).
  Checks: order_system 110 tests + fmt/clippy, terminal tsc/build and 16 tests. Images: BFF
  `assetspush57p`, terminal `assetspush57p4`.
- **2026-12-13 — spot ticket rejects off-step price/quantity before the ledger hold.** A GBP/USD
  order for `0.00001 GBP` returned the durable `202`, reserved funds, reached the spot dispatcher,
  and the engine rejected it as `invalid_order`; the reported intent `213283003389065406877271659117956137909`
  is that order (price `1.3091`, engine sequence `72286`, `log_index 19728`). The GBP/USD
  `base_lot` is `0.01`, so the volume was below one step. The BFF now validates the engine symbol
  `price_tick`/`base_lot` for base-volume spot placements, batches and amends before the ledger
  hold, returning `400` with the step. The ticket applies the same check (exact BigInt decimals;
  quote-volume spot orders skip the base-lot check) and the spot dispatcher now logs the engine
  `RejectReason` for any future engine rejection. Live checks: the invalid body returns
  `400 spot volume 0.00001 is below the 0.01 minimum quantity step`; the ticket shows
  `Invalid ticket · Amount must be a multiple of the 0.01 GBP step` with zero `/demo/api/orders`
  requests; a valid `0.01 GBP` buy at `1.30000` went `202 → open` at sequence 78508 and cancelled
  cleanly; an amend to `0.001` returned the same `400` and left the original order open (sequence
  78712, then cancelled). Checks: order_system 110 tests + fmt/clippy, ledger 75 lib tests +
  fmt/clippy, terminal tsc/build and 16 tests. Images: BFF `spotstep57o`, terminal `spotstep57o`.
- **2026-12-13 — perp ticket rejects off-step price/quantity before reserving margin.** A
  `BTC/USDT` perp order for `0.00001 BTC` returned a durable `202` from the BFF, reserved its
  margin, reached the dispatcher, and the engine rejected it as `invalid_order`; the reported
  `7718697888078150770331` is that order (`log_index 7896`, engine sequence 33489). The instrument
  `qty_step` is `0.0001 BTC`, so the volume was below one step. The BFF now checks the instrument
  `price_tick`/`qty_step` before `PlacePerpIntent`, conditional placement and amend, returning
  `400` with the step before any hold or intent. The ticket applies the same check (exact BigInt
  decimal arithmetic) and shows the step without a request. The dispatcher also logs the engine's
  `RejectReason` for any future engine rejection. Live checks: the invalid body now returns
  `400 perp volume 0.00001 is below the 0.0001 minimum quantity step`; the ticket shows
  `Invalid ticket · Amount must be a multiple of the 0.0001 BTC step` with zero
  `/demo/api/orders` requests; a valid `0.0001 BTC` order went `202 → open` at sequence 41415 and
  cancelled cleanly (a second check on the rebuilt BFF opened 41417 and cancelled). Checks:
  order_system 106 tests + fmt/clippy, perp_ledger 132 lib + integration tests + fmt/clippy,
  terminal tsc/build and 16 tests. Images: BFF `perpstep57o2`, terminal `perpstep57o2`.
- **2026-12-13 — options page traffic: one overview snapshot + websocket pushes.** The page was
  polling `/options/v1/state` once for the selected target (1 s) and once per portfolio target (up
  to 64 targets every 2 s), plus `/options/v1/orders` (1.2 s), a 1 s chain read and the hidden
  spot/perp desk state/assets/events poll. Every state response is ledger-wide, so the portfolio
  fan-out was pure duplication. Added `/options/v1/overview` (the ledger's `user_overview` in one
  read: account, every position, orders, transfers, settlements, aggregate risk); the terminal
  fetches it on load, on a private `/private/stream` event (250 ms debounce) and every 30 s as
  reconciliation. `useOptionsAccount` now only resolves the contract; orders/transfers/settlements
  come from the overview. The static chain now comes from the BFF target catalog
  (`optionsExpiryTs`/`optionsStrike`/`optionsRight`), not a chain poll. One `/options/v1/chain`
  snapshot at page load seeds last/OI/volume; it is not repeated. The public
  `<underlying>@optionMarkPrice` stream then patches every chain row's mark/IV/Greeks/stress/BBO,
  last and volume at 500 ms, and `<underlying>@optionOpenInterest@<expiry>` supplies OI (one
  subscription per expiry). The market-data terminal profile was conflating `optionMarkPrice` as
  latest-value and delivered only the newest contract per window; the stream is now sequenced
  (`StreamKind::OptionMark`) and all 146 pricer contracts arrive. OI is sequenced too, so one
  expiry subscription covers every contract. The per-contract `/options/v1/mark` hook remains only
  as a startup/stream-unavailable fallback: it waits 5 s for the socket map to populate and then
  makes no calls when the stream is healthy. The spot/perp desk poll is paused on the options view
  and `/md/ready` moved from 2 s to 10 s.
  Live on the reported `QQQ-261214-640-C` page over 10 s: `/options/v1/state` **0**,
  `/options/v1/orders` **0**, `/options/v1/mark` **0**, overview **2**, chain **1** (one-shot
  seed, not polled), desk state/assets/events **0**, zero `/mdopt`, one `/md/ws`; chip `mark
  live`, ticket not stale (last **4.33** from the seed, mark 4.325 from the socket), 22 chain rows,
  order history and transactions from the overview. The `qqq@optionMarkPrice` subscription
  delivered **146 distinct contracts** (584 frames in 4 s). A live place/cancel through the private
  stream moved open orders 0→1→0 and order history 6→7 while overview moved 2→5→6 and
  `/options/v1/state` stayed 0. Checks: `order_system` 102 tests, fmt/clippy; terminal
  check/build/6 tests; market-data fmt/clippy and 135 lib + WS tests. Images: BFF
  `chainfields57n`, terminal `chainstream57n5`, market data `chainfields57n`.
- **2026-12-13 — one market-data WebSocket for the options page.** The options page opened
  `/md/ws` (the app-wide `MarketFeedProvider`) plus `/mdopt/ws`: `useOptionsMarket` built its own
  `MarketFeed` for the contract book/tape and `useOptionUnderlyingMark` built another for
  `<underlying>@optionMarkPrice`. The global `/md/info` already carried every options feed, so the
  two were pure duplication. `MarketFeedProvider` now exposes `subscribeFeed` (extra symbol on the
  shared socket, dispatched by frame `s`) and `subscribeStream` (fully-qualified streams whose
  frames are keyed differently); both are reference-counted into the provider's single wanted set.
  `useOptionsMarket` resolves the contract feed from `/md/info` by engine `symbolId` and rides the
  shared socket; `useOptionUnderlyingMark` subscribes to `<underlying>@optionMarkPrice` on the same
  socket and filters the per-contract frames by `u` (the publisher keys `s` by contract, not by the
  subscribed underlying). `/mdopt` remains only the fallback when the global feed does not cover
  options. `/md/info` is now refreshed every 30 s and compared on its routing fields, so dynamic
  discovery or a feed restart reaches the shared subscriptions without a page reload. Live terminal
  `onesock57i4`: a fresh options tab made **one** WebSocket request (`ws://…/md/ws`), **zero**
  `/mdopt/ws` and **zero** `/mdopt/info`; mark chip `mark live`, underlying moving, chain 22, BFF
  mark poll stayed at 6 across 8 s. The service's connection gauge can retain a socket from a
  closed tab until its session drains; the per-tab network list is the authoritative count.
- **2026-12-13 — options targets are addressed by contract symbol, not the internal id.** The
  per-contract target id (`qqq-600c`) is a control-plane/engine `TradingSymbol` name, but the
  terminal was sending it as `?target=…` to every native `/options/v1` read and it appeared in
  response `target` fields, transfer legs, the assets response and the order status URL. Fixed by
  deriving the public id (`QQQ-261225-600-C`) from the catalog terms in the BFF target file:
  `BackendInfo.id`/`label` and every response/status URL/transfer/assets path now use the symbol;
  `DemoApp::options_backend`/`options_backend_by_symbol` resolve both the symbol and the internal
  id, and the native routes accept `symbol=` first (`target=` stays for operator scripts and older
  target files). The terminal client sends `symbol=` for chain/contract/mark/state/orders/margin,
  places with `symbol`, and resolves the options market-data feed from `/info` by the contract's
  engine `symbolId` so `market_data_symbol` is omitted from the options target payload. The
  `BackendInfo` label is the canonical symbol, and the chart note shows the contract symbol rather
  than the feed topic.
  Live `symbol57h3`: `/demo/api/backends` options id/label `QQQ-261225-600-C` with **0** lowercase
  `qqq-` strings; `/options/v1/state?symbol=…` 200 (`target`/`symbol` = canonical), old
  `?target=qqq-600c` still 200; a live 1-lot place returned `202` with
  `status_url=/options/v1/orders/…?symbol=QQQ-261225-600-C`, bound/open at sequence 6, and the
  symbol cancel reached `Cancelled` with the hold released. Browser: 221 options XHRs, **0**
  `target=` and **0** internal ids; mark poll stayed at 6 across 8 s, chip `mark live`, chain 22,
  WS source active, no errors. Checks: `order_system` 102 tests, fmt/clippy; terminal check/build/6
  tests. Images: BFF + terminal `symbol57h3`.
- **2026-12-13 — options mark travel path: push instead of a 1.5 s BFF poll.** Trace: `options-pricer`
  publishes a `MarkView` every 1 s (`--refresh-ms 1000`) on NATS `<prefix>.mark.<underlying>` and
  HTTP `/v1/mark/{underlying}`; `market_data_system` `options_mark` maps each contract to its
  discovered feed symbol, merges the live BBO and publishes `<underlying>@optionMarkPrice` and
  `!index@arr` on the WS. The terminal header/chart instead polled the BFF
  `/options/v1/mark?target=…` every 1.5 s; each call read the contract spec (ledger, 1 s cache), the
  pricer HTTP and the replicated ledger mark. Fixed by `useOptionUnderlyingMark`, which subscribes
  to the published `<underlying>@optionMarkPrice` stream (sampled at 500 ms) and makes the BFF poll
  fallback-only while the stream is unavailable. `mark_json` now reads the ledger mark only when the
  pricer has no entry, and `PricerClient` caches the pricer mark for 750 ms. Market-data `/info`
  advertises `optionMarkPrice`/`optionTicker`/`optionOpenInterest` (market-data `markpath` image
  built for the next feed roll; the terminal subscription already works on the current build).
  Live: terminal `markstream2` + BFF `markcache`; after a reload the `/options/v1/mark` resource
  count stayed at **6** across an 8 s window (previously +5), the chip showed **mark live**,
  underlying **640.39**, the chain rendered 22 rows and the BFF mark endpoint returned the pricer
  mark/limits.
- **2026-12-13 — #57g O(1) LiveContract target lookup.** `render_option_ledger_service_with_live`
  and the BFF `optionsDiscovery` renderer build one `HashMap<(contract, target), &LiveContract>`
  (`live_option_targets`) and use O(1) lookups; the previous per-binding
  `live_contracts.values().find(...)` scan is gone. The rendered `targets.json` and
  `options-targets.json` are unchanged (the quickstart phase/chain-revision assertions pass), so
  this is a pure control-plane CPU win on the 146-contract/148-LiveContract reconcile. Live
  control plane `target57g2` (operator + manager): both target ConfigMaps stayed **byte-identical**
  (`quick-options-ledger-targets` `41b54a1f…`, `quick-orders-options-targets` `eff84c90…`,
  revision 425, 146 targets each), the options chain stayed **146/146** and the operator logged no
  warnings/errors.
- **2026-12-13 — #57f copy-on-write snapshots and indexed history pages.** `Inner.state` is now
  `Arc<OptionState>`: a snapshot takes an O(1) Arc under the lock and encodes the immutable view in
  `spawn_blocking`; a write that overlaps the encode pays one state copy (recorded as
  `options_apply_cow_clones`). The status `/metrics` exposes
  `options_snapshot_{count,last_duration_ms,last_clone_us,last_encode_ms,last_write_ms,last_bytes}`
  and `options_apply_cow_{clones,last_us}`. The history/console reads now use derived indexes:
  newest-first per-user liquidations, a global newest-first order index, a global oldest-first
  pending-outbox index, a per-user settlement set, and a `BTreeMap` account page. Measured at 100k
  positions: **2 µs** Arc clone, 130 ms encode, 38 ms write, 6.28 MB, 170 ms total; the worst-case
  overlapping-write copy is **8.1 ms**. A 1M-position rerun uses the same measurement with more
  memory; the checked-in test uses 100k to keep `cargo test` fast. Tests cover the index ordering/
  bounds, the large snapshot metrics, and the status metric names. Live `snap57f`: `/metrics`
  exposed the new lines, a temporary 5 s snapshot interval built 8 snapshots on the live ledger
  (last 21 ms total: 2 µs clone, 10 ms encode, 10 ms write, 3.03 MB) and the next restart loaded
  the v3 snapshot with stats/positions intact; the worker supervisor stayed **5/5** and the options
  chain **146/146**. The interval was restored to 1800000 ms after the check.
- **2026-12-13 — #53b spot/perp `MarketDataRegistration` and discovery-first feeds.**
  `k8s_control_plane/src/feed.rs` is now the single derivation for the engine publisher args, the
  `LiveContract.feed` block and the `MarketDataRegistration` CR: a declared feed group wins over a
  shard-pinned prefix, then a discovery-only service gets a unique `md.<cell>.<service>.<symbol>`
  subject prefix. A feed group's stream base is an eight-id stride per symbol so two symbols in
  one group cannot overlap. `render_shard` writes one registration per active spot/perp deployment
  (product-classified; options stay with the options-ledger renderer), applied before the engine
  StatefulSet; `MarketDataService.spec.discovery.k8s` services render no static
  `--symbol`/`--nats-subject-prefix`/`--nats-stream-base` args, so a new spot/perp contract needs no
  market-data rollout. The operator's feed status now uses the live `/ready` symbol map for
  discovery services, and a configured mark source waits for its discovered symbol runtime instead
  of being dropped at startup. Tests cover the registration/engine feed match, the discovery-only
  Deployment args, the per-symbol stream-base stride, the discovery fallback prefix and the
  product-scoped registration names. Live: control plane `final53b`, market data `final53b`,
  options ledger `batched57e`; **148 registrations** (146 options + `spot-gbpusd` +
  `perp-btcusdt-perp`), market-data `Ready` with "148 symbols ready", no static `--symbol` args,
  spot/perp `bookTicker` and perp `markPrice` WebSocket frames, both `LiveContract`s `trading`
  with `feedReady=true`, and the options chain **146/146 ready** (the discovery-state gate also
  fixed the idle-chain `ready: 0`). Market-data startup still re-adds the full set sequentially
  (~10 min on the loaded lab TDengine); the old pod served until the new set converged on this
  roll, but a startup-complete readiness gate is a follow-up.
- **2026-12-13 — #57e batched options workers and bounded rollouts.** `options-risk` and
  `options-expiry` now accept a repeated `--contract` list and drive every contract in one process;
  `options-expiry` reads per-contract terms from the rendered `expiry-N.json`
  (`--contracts-file`), and its child name carries the file fingerprint so a listing rotation
  replaces that child instead of leaving stale terms. The supervisor renders one batched expiry and
  one batched risk child per cell (5 children for the 146-contract quickstart instead of 295),
  starts/stops at most `workers.rolloutBatch` (default 8) changed children per reconcile tick, and
  `spec.workers.contractsPerWorker` (default `0` = per cell) optionally shards a huge chain.
  `supervisor` is now the default `OptionLedgerWorkers.mode`; the per-contract Deployment mode
  remains for isolation/diagnostics. The 1,024-child cap is a pathological-config safety net
  rather than the ~500-contract operating limit. Tests cover multi-contract risk/expiry sets,
  unknown-contract isolation, per-contract expiry terms, chunking and the bounded start batch.
  Live (`batched57e`): the supervisor converged to **5/5 children** (`dispatcher`, `ingestor`,
  `bridge`, `expiry-0-96ecb19d`, `risk-0`); the risk child carried all 146 `--contract` ids and
  the expiry child read 146 entries from `expiry-0.json`; supervisor CPU fell from ~155m to ~26m
  in the same 60 s window; `options-risk --once --contract 11 --contract 12` scanned two contracts
  against the live ledger, and the options chain reached 146/146 ready.
- **2026-12-12/13 — options ledger #57a–#57d and #50c.** **#57a** added the derived
  `(contract,user)` position index and `positions_by_contract`; the risk worker pages only its
  contract (supervisor idle ~31–35 mCPU after the change). **#57b** added the incremental
  per-contract OI/position counter; `contract_risk(s)` no longer scans positions. **#57c** added
  follower-preferred postcard reads (`ReadRequest.binary`) with the `min_seq` barrier, leader
  fallback and a JSON mixed-version fallback; a three-voter HA test covers a follower member read.
  **#57d** added `optionsExpiryTs`/`optionsStrike`/`optionsRight` to the dynamic target file so
  the BFF resolves an option symbol from the catalog without probing every backend. **#50c** now
  charges the liquidation penalty from collateral left after cost/fee, credits the paid amount to
  the insurance pool and folds the unpaid remainder into the close deficit; wire/snapshot are
  **v3** (v2 snapshots migrate with `penalty: 0`). Live: options ledger/BFF `penalty50c`, pricer
  `penalty50c`, 295/295 children, 146/146 chain; OI, chain, ticker/depth and the existing v2
  liquidation record read back healthy with `penalty: 0`.
- **2026-12-12 — TODO queue consolidation.** Removed completed ranked rows **#53a**, **#54-S3**
  and **#49c** from the active queue; their evidence stays in the entries below. Added **#57a–#57g**
  from the options ledger performance/scale review and re-ranked the remaining work into one queue
  (**18 P1 and 9 P2**). Also corrected the stale two-worker-pod and static-target-file notes in #54.
- **2026-12-12 — spot `gbpusd` close-only incident.**
  Target 1 (`gbpusd`) was closed at 10:25:50 with reason `ledger rejected ingest: amend_pending`.
  The page was a fill racing a pending amend; the amend confirmed and the ingestor later applied
  the page (cursor 38), but the close-only gate stayed because only an operator can reopen it.
  `ledger-cli reconcile --target 1` was clean (1 engine order, 1 ledger intent, no mismatches), so
  the target was reopened at seq 4636; a post-only GBP/USD buy bound at engine sequence 46 and a
  cancel completed, and the book/ledger match again. Root fix: the ingestor now retries an
  `AmendPending` rejection for the same 5 s grace as an unknown sequence before closing the target
  (`ConfirmAmend` lands just after the engine write; a stuck amend still closes after the grace).
  Unit test `amend_pending_waits_for_confirm_grace_then_closes` covers it; the live ingestor rolled
  to `matchengine-ledger:amend-grace`, target status is open, `ledger_targets_close_only=0`, and a
  follow-up spot order dispatched and cancelled normally.
- **2026-12-12 — local terminal private-stream 403.**
  The terminal nginx forwarded `Host: $host`, which drops the port; behind the `127.0.0.1:8080`
  port-forward the BFF's same-origin check saw `Origin: http://127.0.0.1:8080` against host
  `127.0.0.1` and rejected `/private/stream` with 403. The BFF locations now send
  `Host: $http_host`; the handshake reaches the key check and the options page private stream
  connects with no console errors.
- **2026-12-12 — spot terminal `!index` 400s.**
  `/md/info` lists the synthetic option streams `!index` and `!optionSymbol` before tradeable
  symbols. The shared feed seeded from the first entry, the spot selector classified unknown
  symbols as spot, and `?view=spot` therefore polled `/demo/api/state|assets|events` and
  `/md/klines` with `target=!index`; the BFF and history service rejected each with 400. The feed
  now seeds from the first non-synthetic symbol, the spot/perp selectors only list symbols with a
  matching desk target, and the App switches to a valid target when the active view's symbol has
  none. Live terminal `spot-target`: a fresh `?view=spot` load has zero failed requests and the
  GBP/USD book/trades render.
- **2026-12-12 — options worker-supervisor idle CPU.**
  Root cause was not the supervisor process (about 1m): the combined 295-child pod ran one expiry
  child per contract at 250 ms and one risk child per contract at 1 s, all against one 1-core
  cgroup. The 146 risk children each read the contract, the contract risk row and a **global**
  `positions_page` on every tick (~438 ledger reads/s); the expiry children woke 4x/s even though
  the spec cache skipped the ledger read; the ingestor re-issued 146 engine event long-polls every
  250 ms. The pod averaged ~117m CPU and showed cgroup throttling during aligned bursts. Fix: idle
  defaults are now `pollMs: 1000` (event long-polls still return as soon as the event log advances,
  so fill delivery is unchanged) and `riskIntervalMs: 2000`; the risk child caches the immutable
  contract spec for 30 s; the supervisor now replaces a running child when its args/binary change
  instead of waiting for a pod restart. Live: 146 contracts / 295 children dropped from ~117m to
  ~47m CPU (60 s cgroup average; top samples 46-63m) with 295/295 children ready and the ledger
  chain 146/146. The risk child also caches the contract spec for 30 s (risk CPU ~27m → ~21m). A
  live `riskIntervalMs` 2000 → 2500 → 2000 edit replaced only the 146 risk children with the
  supervisor pod UID unchanged (15 s and 75 s ConfigMap propagation), proving the changed-spec
  restart. Follow-up: a contract-scoped `positions_by_contract` read/index so a risk child
  does not page the global position table (latent cost at 1M positions), and an optional batched
  risk process.
- **2026-12-12 — #54-S3 LiveContract-driven dynamic target catalog.**
  The operator now renders the reloadable options target files from the `LiveContract`
  projection: `<cell>-targets` (`targets.json`) and `<system>-options-targets`
  (`options-targets.json`) carry a root `catalogRevision` plus per-target `phase`, `chainRevision`
  and `liveRevision`. `LiveContract.status.chain_revision` is sourced from
  `OptionLedgerService.status.chain.revision`, and `status.family_shard`
  (name/phase/ready/replicas/children) exposes the supervisor shard. `LiveContractEngine` and each
  engine member carry the numeric `raft_id`. The BFF, `options-dispatcher` and `options-ingestor`
  parse the revision and log it on reload while still swapping the target set only on a content
  hash, so a new strike or expiry hot-adds without a rollout and an unchanged revision costs no
  reload. Tests cover the projection fields, the annotated cell/system target files and the
  revision parsing in both workers. Live: 146/146 targets annotated at `catalogRevision` 364,
  `LiveContract.status.chain_revision` 364, family shards `quick-options-qqq-261225` +
  `quick-options-261214/15/16`; the BFF, dispatcher and ingestor each logged one revision-364
  reload and no idle reload; a post-only 600C buy bound and cancelled with the hold released.
- **2026-12-12 — #53a `LiveContract` read-model projection.**
  Added the namespaced `LiveContract` CRD (`livecontracts.matching.io`, status subresource) and an
  operator-only projector that joins the catalog and engine/market-data/ledger observations into
  one document per contract. Spot, perpetual and options contracts are named
  `<product>-<contract_id>`; `spec` holds terms, engine placement/member set, feed identity, the
  options ledger reference, grouping and the audit source list; `status` holds the phase,
  readiness, leader, contract-applied flag and a monotonic per-contract `revision`. The projector
  writes only changed documents; unchanged reconciles leave `status.revision` and timestamps alone.
  Options phase follows the replicated ledger status when present and the listing calendar
  otherwise. B1 left `risk`, `settlement`, `chain_revision` and spot/perp ledger status for
  #53d; the #53b feed slice, #53c group projection and #53d settlement/tombstone slice are
  landed. The operator loads existing objects during `load_view`, and the manager's CRD
  catalog store ignores the derived kind.
  Live quickstart evidence: the CRD/RBAC were applied, then the `live-contract3` operator image
  created **148 objects** (146 option + spot GBP/USD + perp BTC/USDT) with
  `live_contracts=148` on the first reconcile and `live_contracts=0` on idle reconciles; the
  static 261225 call is `phase=trading`, a generated 261214 call is `phase=ready`, and
  spot/perp are `phase=trading`. `status.revision` stayed 1 with an unchanged `updatedAtMs` across
  idle reconciles. A follow-up projection fix for the static spot/perp feed prefix rewrote only
  those two objects (`live_contracts=2`, revision 2) while every option stayed at revision 1,
  demonstrating the per-contract diff path. The projected documents carry terms, the
  supervisor/dedicated engine and member set, feed registration/prefix/readiness, the options
  ledger ref, grouping and status.
  Tests: `k8s_control_plane` fmt/clippy/`cargo test --locked`, including the CRD round trip and a
  quickstart projection/revision test (23 contracts, stable no-op, one revision bump on a ledger
  phase change). Design:
  [`docs/CONTRACT_BILLBOARD.md`](./CONTRACT_BILLBOARD.md) §7.1.1.
- **2026-12-12 — one options worker-supervisor pod per cell.**
  `options-risk`, `options-expiry`, `options-dispatcher`, `options-ingestor` and `options-bridge` now
  run as children of one `options-worker-supervisor` pod per options cell. The supervisor's
  `workers.json` entries carry an optional per-worker `binary`, so the renderer emits one
  `<name>-workers` ConfigMap and one `<name>-worker-supervisor` Deployment instead of two
  per-component supervisor pods plus three singleton Deployments. The child count is
  `2 × contracts + 3`; the cap is 1,024 and cells above it are rejected instead of truncated. The
  pod template and child cap do not change on daily rotation, shutdown signals all children in
  parallel under a 60 s grace period, and the combined `workers` role is admitted to the options
  ledger API while the spot ledger policy admits the options-bridge child to the escrow API. The
  quickstart sizes the pod at 200m/512Mi requests and 1 CPU/1Gi limits; the 82-contract reference
  uses 100m/256Mi and 1 CPU/2Gi. The pod allocation scheme is in
  [`docs/options/OPTIONS_SYSTEM_DESIGN.md`](./options/OPTIONS_SYSTEM_DESIGN.md#worker-supervisors-and-pod-allocation).
  Live quickstart evidence: the five worker pods became one
  `quick-options-ledger-worker-supervisor` pod with **295/295 children and 0 rejected**, measuring
  **~150m CPU / ~390Mi memory** (request budget fell from 430m/1120Mi to 200m/512Mi); `status.chain`
  stayed **146/146** after the operator's worker selector learned the `workers` role, and a
  post-only buy bound at engine sequence 4 and cancelled through the combined dispatcher/ingestor
  with the hold released. The pricer index-feed memory limit was raised from 32Mi to 128Mi: its
  OOM crash-loop left the pricer Service endpoint-less and blocked the operator's chain-anchor
  lookup, which in turn skipped the options render. Tests: `options_ledger` fmt/clippy/test;
  `k8s_control_plane` fmt/clippy/`cargo test --locked`, including combined-supervisor ConfigMap,
  NetworkPolicy and quickstart assertions.
- **2026-12-12 — options shard naming with underlying/expiry and state-preserving rename (#56 follow-up).**
  Generated date shards are named `<prefix>-<underlying>-<YYMMDD>`
  (`quick-options-qqq-261225`), and `OptionListingPlacement.templateShard` lets the static chain keep
  that name while `placement.shard` stays the generated-shard prefix. Renaming the live static
  `quick-options` shard would normally recreate its StatefulSet/PVCs and discard 20 per-contract
  engine logs, so `SymbolShard.spec.workloadName` pins the previous Kubernetes workload name: the
  catalog name is `quick-options-qqq-261225`, but the StatefulSet `quick-options`, headless/slot
  Services, pod DNS, labels, `data-quick-options-N` PVCs and retention selectors are adopted in
  place. The renderer, operator observation/actuation/rollout/status, reconcile plans, console
  proxy, image inventory, backup PVC selector and migration plans resolve Raft/DNS names through
  the pinned workload; validation requires a DNS label ≤45 characters, unique across shards and not
  shadowing another catalog shard. Generated date shards never inherit the pin. Retirement now
  deletes each contract's generated `TradingSymbol` (previously left orphaned) and finds date
  shards by their `matching.io/options-chain`/`-date` labels, so a date shard is still removed when
  an earlier reconcile already pruned its deployments.
  Live quickstart evidence: `quick-options-261211` finished with **42 `Delisted` contracts and 42
  settlements** (`contracts_settled: 42`, `settlements: 42`, zero pending outbox), then its 42
  `TradingSymbol` CRs, empty shard and 3 pods were removed (the PVCs were re-marked for deletion
  after a 7-day window, now the lab operator default).
  The rename of `quick-options` → `quick-options-qqq-261225` (operator paused, CR swapped, 20
  `shardRef`s and `templateShard` updated) reconciled with `applied=384 pruned=0`: the StatefulSet
  UID, all three pod UIDs, PVC UIDs and restart counts stayed identical, the shard reports
  `Ready 20/20`, and a cancel intent on a pre-rename order (engine sequence 2) settled through the
  ledger outbox → dispatcher → engine → ingestor with the hold released. The generated
  `quick-options-261214/15/16` shards remained `3/3` Ready throughout. Operator/manager image:
  `matchengine-k8s-control-plane:operator-workload2` (the image picker maps pinned workloads back to
  catalog shard names). Tests: `k8s_control_plane` fmt, Clippy,
  `cargo test --locked` (342 lib + integration), including the pinned-workload render and
  validation cases and the quickstart manifest assertion. Design:
  [`docs/options/OPTIONS_DAILY_EXPIRY.md`](./options/OPTIONS_DAILY_EXPIRY.md) §11.1.
- **2026-12-12 — expiry supervisor idle CPU (contract-spec cache and settled short-circuit).**
  The quickstart expiry supervisor ran 146 children at a 250 ms cadence, and each child read the
  full replicated `OptionContractSpec` on every tick (~584 ledger reads/s) even when its contract
  was days from the cutoff. The measured pod CPU was ~115m, with the options ledger at ~131m.
  `options-expiry` now caches the spec for 30 s with an `Arc`, invalidates it on every local status
  write, returns immediately for a `Settled` contract (so it no longer submits an empty
  `SettleExpiryBatch` every poll when delisting is disabled), and logs only phase
  changes/cancels/settles instead of every tick. After the
  `matchengine-options-ledger:options-expiry-cache` rollout, the expiry supervisor measured ~34m
  and the options ledger ~36m averaged over 60 s, with `Ready 146/146` and all children running;
  the risk supervisor is now the largest worker at ~74m and is the next CPU target. Tests:
  `options_ledger` fmt/clippy/full suite; the settled-worker case now asserts no extra settlement
  page while still adopting the replicated price.
- **2026-12-11 — options lifecycle/ticker/OI, private Greeks/risk and NATS-KV listen keys (#49c-3/49c-4/49c-5).**
  Public market-data now serves `!optionSymbol` (time-derived registration phase, full refresh
  every 30 s), a 24 h rolling `<symbol>@optionTicker` emitted on BBO/trade updates, and
  `<underlying>@optionOpenInterest@<exp>` from a once-per-minute BFF `/eapi/v1/openInterest` poll
  on a separate task. The BFF reads the ledger's new bulk `contracts`/`contract_risks` keys and one
  pricer mark per underlying, so a chain-wide OI read no longer makes 146 per-contract reads. The
  private hub emits aggregate `GREEK_UPDATE` for held contracts and transition-only
  `RISK_LEVEL_CHANGE` from the new `UserOverviewView.risk`; the terminal keeps its REST mark poll.
  Listen keys moved to a shared NATS JetStream KV bucket (`quickstart-options-listenkeys`,
  60-minute max age) with a process-local fallback, `<bucket>.revoked` cross-replica close and an
  8,192-connection per-replica admission cap. The quickstart NATS config enables JetStream and the
  control plane renders the bucket/URL, the OI URL and the pricer/BFF NetworkPolicy egress.
  Lab evidence: `!optionSymbol` returned a `LISTED` contract; `qqq-261211-635-c@optionTicker`
  reported `o/h/l/c=1`, `v=2`, `n=2`; a `GREEK_UPDATE` carried delta/gamma/theta/vega and a
  `RISK_LEVEL_CHANGE` carried `health=1000`, `level=NORMAL`; OI returned
  `QQQ-261211-580-C`/`261211`; a key created on one BFF replica opened a socket on another; the
  `optionsMark`/`!index@arr` mark frames, private order pushes and `Ready 146/146` chain stayed
  live. 49c-5 evidence: a graceful ledger restart sent `1012` and the client reconnected; a BFF
  replica restart kept the NATS-KV key; a 5,000-connection burst returned 5,000 snapshots with zero
  errors in 9.9 s; cross-replica `DELETE` closed the socket on the other replica. A 10k capacity
  run and terminal mark adoption are optional follow-ups.
- **2026-12-11 — options mark/index public streams (#49c-3 mark/index).** The pricer `MarkView`
  entries now carry the canonical public contract `symbol` (rendered from the options control
  plane's `contracts.json`), and `MarketDataService.spec.optionsMark`
  (`underlying`/`underlyingId`/`pricerUrl`/`natsSubject`/`pollMs`) starts a market-data options
  mark source. The source subscribes to the pricer NATS subject (HTTP `/v1/mark/<id>` fallback),
  maps each mark to its discovered runtime symbol, merges the live BBO and publishes
  `<underlying>@optionMarkPrice` as one latest-value frame per contract (mark, IV, bid/ask IV,
  Greeks, stress IM/MM, `bo/ao/bq/aq`, `h`, epoch) plus `!index@arr` as the Binance index array.
  A quiet source republishes the last view with `h:false`. Synthetic stream owners (`qqq`,
  `!index`) are excluded from `/ready` so they cannot block the cell. The quickstart renders
  `optionsMark` for QQQ and the control-plane network policy admits the pricer port. Lab evidence
  on OrbStack: the pricer served 146 marks with `symbol`, and a `/market/stream` subscription to
  `qqq@optionMarkPrice`/`!index@arr` returned the contract mark frame and the index array. Tests:
  pricer symbol propagation, options mark decode/stale/payload, option stream parsing, the
  combined alias, and the control-plane render/validation. The lifecycle/ticker/OI,
  Greeks/risk and NATS-KV listen-key follow-up is the entry above.
- **2026-12-11 — options public aliases and private user-data WebSocket (#49c-1/#49c-2).**
  Market-data added `/market/stream` and `/public/stream` as bare control sockets or `?streams=`
  combined streams. `optionTrade`, `optionBookTicker` and `optionDepth…` normalize onto the
  engine feed names (`trade`/`bookTicker`/`depth…`); the combined wrapper keeps the client's
  subscribed spelling while the registry uses one canonical key. The options ledger added the
  additive server-streaming `StreamUserEvents` RPC (ordered per-user `OrderChanged`/`Fill`/
  `RiskChanged`/`TransferChanged` events derived from the existing apply loop, with a local
  bounded broadcast and a `resync` marker after lag) and `GetUserOverview` (one atomic all-contract
  account/positions/orders/transfers/settlements read). The BFF added `options_private.rs`
  (`OptionsWsHub`, a 60-minute process-local `ListenKeyStore`, one ledger feed per replica, and
  the Binance `SNAPSHOT`/`ORDER_TRADE_UPDATE`/`ACCOUNT_UPDATE`/`BALANCE_POSITION_UPDATE`
  projector), `/private/stream`, a native `/ws/<listenKey>` alias, and
  `POST/PUT/DELETE /options/v1/private/listen-key`; `/eapi/v1/listenKey` shares the same store.
  The terminal added `useOptionsPrivateStream`: it creates/keepalives a key, opens the same-origin
  socket, refreshes the account/orders/portfolio hooks on pushes, shows `private live` vs
  `polling`, and keeps the 1 s REST polls as the reconnect fallback. nginx proxies
  `/private/stream` with the WebSocket upgrade. Lab evidence (OrbStack quickstart, 146 options
  contracts): a native `SNAPSHOT` arrived immediately, a 1-lot QQQ buy pushed
  `ORDER_TRADE_UPDATE x=NEW`, amend pushed `x=AMENDMENT` with the new price, and cancel pushed
  `x=CANCELED` on the same socket with no poll in between; a combined
  `/market/stream?streams=…@optionBookTicker` subscription returned the wrapper with the alias
  name. Tests: ledger user-event/overview e2e, listen-key lifecycle/hub fan-out, combined alias
  and option-name normalization, and the existing 101 order-system tests. The follow-up lifecycle/
  ticker/OI, Greeks/risk and NATS-KV work is the entry above. No new pod, CRD or controller was
  added.
- **2026-12-11 — live-index 21-strike ladders and one supervisor per expiry chain.** The listing
  policy now runs `strike.anchor: live_index`, wants at least 20 strikes (`minStrikes`, default 20;
  `eachSide` default 10) and freezes a date's ladder once it has a consistent binding, so a moving
  index cannot shift contract ids across strikes. `placement.shardPerExpiry` clones the placement
  supervisor template to `<shard>-<YYMMDD>`; each clone gets its own NATS subject suffix and stream
  range, and the operator creates the generated `SymbolShard` before its deployments (RBAC now
  allows shard create/delete). The live-index resolver also accepts an `OrderSystem.spec.
  optionsDiscovery` pricer entry, so a discovery-only BFF no longer needs a static options target.
  The OrbStack quickstart materialized 12-11/12-14/12-15 as 21-strike ladders (580–680 at 5-point
  spacing, centered on the live QQQ index 627.92) in three new 3-pod supervisor shards:
  `quick-options-261211`, `quick-options-261214`, `quick-options-261215`, each running 42 children
  per pod. Together with the 20 static 12-25 contracts the BFF/terminal served 146 contracts/4
  expiries, `status.chain` reached 146/146 ready and `ChainReady=True`, and a 12-11 630 call trade
  filled at engine sequence 177. Old 585M contracts from the pre-enhancement ladder remain unbound
  ledger history; the new block is 685M. Tests: live-index ladder centering/minimum, frozen
  ladder, per-expiry shard/stream isolation, materialization idempotence, discovery anchor and
  quickstart rendering.
- **2026-12-11 — operator stops reconciling on its own status writes.** The CRD watches now keep a
  per-stream `metadata.generation` map and only wake the reconciler for spec changes, deletes or
  the initial sync; status-only updates no longer self-trigger. `OptionChainStatus.lastReconcileMs`
  was removed because it changed on every pass, making the operator's own status write a wake-up
  source. On the 26-contract lab the operator went from ~189m CPU and 27 reconciles/10s to ~1m and
  the 5s resync cadence. The 146-contract/384-workload expansion briefly raised idle CPU to ~61m
  because every resync applied all objects and reconnected to all 438 engine probe endpoints. An
  apply cache (only changed objects; periodic full apply every 5 min), one shared keep-alive HTTP
  probe pool and a 60s quickstart resync brought the measured idle average from ~41m (30s resync)
  to ~15.5m with 2 reconciles/120s, while `status.chain` stayed 146/146 and idle resyncs reported
  `desired_objects=384 applied=0`. Spec changes still wake the operator immediately through the CRD
  watches. Tests: apply-cache skip/eviction, generation-filter status update and stable
  chain-status projection. Deployed as `matchengine-k8s-control-plane:operator-cache3` with
  `--resync-seconds 60` in the quickstart manifest.
- **2026-12-11 — quickstart daily-chain experience profile (26 contracts/4 expiries).** The
  checked-in `quickstart/platform.yaml` now enables three daily dates at one 650 strike each
  (`openTime: "00:00"`, `liveExpiries: 3`, `eachSide: 0`, `firstContractId: 500000000`) under
  `packing.maxProcessesPerPod: 64`. The operator materialized 12-11, 12-14 and 12-15 alongside the
  20 static 2026-12-25 contracts: 26 contracts/4 expiries, `status.chain` 26/26 ready and
  `ChainReady=True`, with 26 engine children per pod on the three ready supervisor pods (78
  processes total) and zero child restarts. Only 12-11 was `Trading`; 12-14/12-15 stayed `Listed`
  behind their `openTs` gate.
  Generated `OptionContractBinding.engineId` is `0` (a valid BFF leader hint and the
  dispatcher/ingestor cursor namespace), while the replicated `target`/`contract` ids carry routing
  identity; the generated BFF targets resolved through `<system>-options-targets`, and a 12-11 650
  call buy bound at engine sequence 0. The discovery-only market-data service was restarted once to
  drop stale symbol ids from the earlier 30-contract block; it then served 26/26 live symbols, and
  the pricer quoted 26/26 contracts. The terminal, ledger and BFF ran the `0.0.35` images; the
  terminal was rolled from `0.0.34` to `0.0.35`. No code changed in this pass; the manifest and
  evidence are the source of the counts.
- **2026-12-11 — #56 daily options expiry and next-date chain rotation (complete).** D1b added
  `status.chain` (revision, next listing, per-expiry ready/phase) and the
  `ListingPartial`/`ChainReady`/`SettlementPending` gate over engine/market-data/ledger/worker
  observations, the `<cell>-pricer` projection and the `previous_close` `previousCloseUrl` source.
  D2 added the ledger bootstrap hot reload (128-command batches), the atomic BFF dynamic target
  merge, dispatcher/ingestor target-file reconciliation and the rendered `<cell>-targets` /
  `<system>-options-targets` projections. D3 added ledger-aware settlement phases (no false
  `Settled`), a multi-shape settlement adapter (`{price}`, `{close}`, kline arrays), retention-gated
  CR/binding retirement and the supervisor `--data-retention-days` data-dir prune. R1 bounds the
  ledger's terminal state (10k contracts, 500k settlement records, 100k decisions/transfers, 1,024
  insurance pools) with deterministic sorted-key pruning; R2 ignores stale/terminal checkpoint
  marks; R3 archives pruned rows to `--archive-dir` JSONL; R4 guards the reduce-only fill race. The
  quickstart lab (images `0.0.35`) reached `status.chain` **40/40 ready, revision 23** and a BFF
  chain of **40 contracts / 11 expiries**; `scripts/options-daily-rotation.sh live` raised
  `liveExpiries` from 2 to 10 with **no pod restart or UID change** (engine 3×0, ledger/workers 0,
  BFF 0, manager/operator 0; the bridge and pricer kept their pre-existing counts of 1), and a buy on the
  operator-rendered dynamic target `qqq-650c` bound at engine sequence 2 (`state=open`,
  `held=100`). Tests: planner/materializer, readiness/revision, dynamic target files, 30-day
  deterministic rotation, retention caps/archive, mark filtering, reduce-only guard, settlement
  adapter, retirement predicate and the supervisor data-retention case. Design and evidence:
  [`docs/options/OPTIONS_DAILY_EXPIRY.md`](./options/OPTIONS_DAILY_EXPIRY.md).
- **2026-12-11 — TODO cleanup.** Removed the completed active sections for #45, #47 D0–D3, #48,
  #49a/#49b, #50a/#50b, #51/#52, #55 and #56 R0/D0/D1a, plus the finished perp performance audit;
  their detailed entries remain in the 2026-12-03 through 2026-12-11 History entries and git
  history. The active roadmap now keeps only open follow-ups: #47 D4, #50c, #53, #54 S3–S5,
  #56 D1b–D4/R1–R4 (completed later on 2026-12-11) and the platform/backlog items. No code
  changes.
- **2026-12-11 — #56 D1a daily-chain materialization.** Added deterministic supervisor slot/HTTP
  port allocation to the planner (date ring × ladder, capacity/occupied-slot checks) and a pure
  `options_chain::materialize` that builds the expiry, series, symbol, deployment and route CRs,
  verifies immutable terms, appends the binding union and reports conflicts. The operator applies
  the generated objects with chain labels, patches the service bindings and reloads the catalog in
  the same reconcile; materialization failures skip that service instead of pruning it. `openTs`
  now flows through `OptionExpiry`/`BootstrapContract` (future dates bootstrap `Listed`), the
  expiry worker accepts `--open-ts` and promotes at the open, the operator phase reports `Listed`,
  and the one-expiry-per-supervisor guard is removed. Tests: planner slots/ports, idempotent
  materialization, two live dates in one shard, slot/capacity/underlying conflicts, bootstrap and
  worker openTs promotion. The live ledger/pricer/BFF projections and readiness gate (D1b) and
  zero-restart pickup (D2) remain.
- **2026-12-11 — #49c WebSocket design.** Wrote
  [`OPTIONS_WEBSOCKETS.md`](./options/OPTIONS_WEBSOCKETS.md). The design keeps the existing
  deployment count: the options ledger adds an ordered `StreamUserEvents` feed derived from its
  apply loop plus a one-call `GetUserOverview`; the BFF adds an `OptionsWsHub`, a NATS JetStream KV listen-key
  store and the Binance event projector; market-data adds `/market/stream` and
  `/public/stream` aliases plus an options mark/symbol projection; the terminal adds a
  private-stream hook with the current 1 s polls as fallback. A JetStream KV bucket on the existing NATS
  deployment (JetStream enabled) and WebSocket ingress/nginx routes are the only new infrastructure
  pieces. Slices
  49c-1 (public aliases) through 49c-5 (HA/soak); public OI/ticker and one-active-key semantics are
  explicit later decisions. The 49c-1/49c-2 implementation is recorded in the entry above.
- **2026-12-11 — #56 R0/D0 deployed to the OrbStack quickstart.** Built the control-plane and
  options-ledger `0.0.34` images (unchanged quickstart images re-tagged to the same version) and
  rolled the `match-quickstart` manager/operator and options cell only, leaving the other products
  on their existing pods. The single-voter options ledger replayed its WAL, trimmed the closed
  position (digest counts `positions` 2→1), stayed `Ready 1/1` with 20 contracts and
  `discoveryReady=true`, and the static chain still serves 20 contracts through
  `/options/v1/chain`. `GET /api/v1/option-ledger-services/quick-options-ledger/plan?anchor=630.35`
  returns 200 with the Dec 11/Dec 14 dates, deterministic 650-call IDs and
  `capacity_exceeded` (20 live + 36 planned vs `maxProcessesPerPod: 20`) without writing. The
  quickstart manifests now pin `0.0.34`, add the `listing` block and the generated-kind
  `create/delete` RBAC rule. D1–D4 remain; the lab shard must grow before a two-date plan can fit.
- **2026-12-11 — #56 audit hardening.** Reviewed R0/D0 line by line. Fixed: `Settled`/`Delisted`
  now reject live orders as well as open positions; a stale target gate cannot be recreated after
  delist; a zero-size position with residual margin now fails `validate` instead of lingering as
  unclaimed `held`; the planner rejects non-positive anchors, impossible dates, invalid underlying
  names, oversized live-expiry/lead/each-side policies, and reports a missing placement shard.
  Settlement (`Settling`) now refuses even reduce-only orders, `SettleExpiryBatch` refuses to
  start/continue with a live order, and liquidation is refused from `Settling` onward, so no
  order or forced close can race settlement pages. Learner snapshot install now applies the same
  closed-position trim as a local restart. New tests cover
  the order guards, post-delist gate write, dust validation, settlement-start refusal, planner
  caps/date checks and the shard-missing API conflict. Residual finding tracked as **#56/R4**: a
  reduce-only order can still open the opposite side if another order closes the position before
  its fill. `cargo test --locked`, Clippy and fmt pass for both crates.
- **2026-12-11 — options daily-chain schema and read-only planner (#56/D0).** Added the additive
  `OptionLedgerService.spec.listing` block (underlying, session/calendar, strike ladder, contract
  terms, settlement, placement, retention), `status.chain` and
  `OrderSystem.spec.optionsDiscovery`; existing CRs serialize unchanged and a listing-enabled
  cell may start with no contracts. The pure planner in
  `k8s_control_plane/src/options_plan.rs` resolves UTC/`America/New_York` civil time with US DST,
  holidays and early closes, applies `listingLeadTradingDays`, rounds/dedupes the anchored strike
  ladder, derives deterministic contract/target/symbol ids
  (`firstContractId + dayIndex*block + strikeIndex*2 + rightBit`) and reports binding, overflow,
  series and shard-capacity conflicts. `GET
  /api/v1/option-ledger-services/{name}/plan?nowMs=&anchor=&underlying=` previews the plan and
  writes nothing, and the operator RBAC now grants `create/delete` on the five generated catalog
  kinds. Tests cover the worked 650-call id (185200908), exact DST/UTC instants, holiday and
  early-close listing shifts, zero lead, rounding/limits, the invalid-schedule matrix, capacity
  boundaries, idempotent bindings, exact next-listing/due times and the no-write API path with
  anchor/underlying overrides and 404. `cargo test --locked`, Clippy and fmt pass.
- **2026-12-11 — options ledger R0 dead-state removal (#56/R0).** Implemented the retention
  first slice from [`OPTIONS_DAILY_EXPIRY.md`](./options/OPTIONS_DAILY_EXPIRY.md) §13. A full
  close, liquidation or settlement now deletes the position and its per-user index entry instead
  of retaining a zero-size `Closed` row (margin dust is kept so `validate` still fails loudly).
  Settlement completion removes `settlement_cursor`; delist removes `target_status` and
  `reduce_reserved` but keeps `engine_cursors` until terminal pruning. `trim_terminal_on_load`
  converges an older snapshot. Terminal transitions are now fail-closed: `Settled` requires a
  replicated settlement record and no open positions, `Delisted` only follows `Settled` with no
  open positions, a delisted contract never regresses, and a duplicate `SettleExpiryBatch` is an
  idempotent `done`. A late fill for a settled/delisted contract and a target-status write for a
  pruned target are ignored. No wire command or snapshot shape changed; replay semantics did, so
  every options voter must run the same release or the group must be stopped. New coverage:
  `state::tests` full-close/trim/delist/late-fill/old-snapshot-hash/unknown-target cases, an
  `options_e2e` full-close read/snapshot round trip (positions page and `contract_risk`) and the
  delisted settlement replay. `cargo test --locked`, Clippy and fmt pass.
- **2026-12-11 — options liquidation review and daily-expiry design.** Audited
  `OptionState::liquidate_position` and the `options-risk` worker against the documented
  insurance/shortfall waterfall; extended the e2e liquidation test with long-position,
  stale-epoch, wrong-position-sequence and out-of-band-price guards, added a
  cancel-working-orders-before-liquidation worker test, and verified a live forced close (margin
  release, fee, insurance draw, recorded shortfall, frozen decision persisted through a pricer
  restart). The audit found the documented `liquidation_penalty` is never charged; recorded it as
  P1 **#50c** (no policy currently sets a nonzero value). Wrote
  [`OPTIONS_DAILY_EXPIRY.md`](./options/OPTIONS_DAILY_EXPIRY.md): a daily listing/next-date
  workflow planned inside the existing Lease-elected `match-operator`, one long-lived packed
  supervisor shard, deterministic IDs, zero-restart pickup, fail-closed readiness/settlement and a
  ledger retention audit with bounded-terminal-state slices. Merged the implementation plan into
  the ranked queue as P1 **#56** (D0–D4, R0–R3), then placed R0/D0–D2 at rank 9 ahead of the
  `LiveContract` billboard (#53a) and D3–D4 after #53a/#54-S3, because the billboard is a read
  model and daily rotation is its producer. No new Kubernetes workload or CRD, and no
  production code change beyond the liquidation guard tests.
- **2026-12-10 — roadmap priority review.** Added the P0–P3 rubric, aligned parent/child priorities,
  made untagged P1 pieces explicit, moved the deferred gateway (#12) to P2 (P1 on its trigger),
  marked #53a implementation-ready, set #54 S4/S5 to P2 after S3, and clarified that P0/P1
  security/feed/rollout gates run before the options close-out while options remains the top
  product track. No code changes.

- **2026-12-10 — options integration coverage (#55a–#55j).** Added end-to-end tests for reduce-only
  side/reservation gates (`options_e2e`), nonzero maker/taker/settlement fees and partial fills,
  policy caps/stale epoch/max margin/open-interest and bridge-backed gates, OTM/empty-contract
  settlement, worker delist/source-failure/replica-price adoption, engine rejection and
  superseded-amend/cancel-after-fill races (`options_pipeline`), expired-cursor close-only, a
  pending-outbox claim after a leader kill and late-learner snapshot install (`options_ha`), the
  terminal-facing native BFF reads and the remaining eapi order/OI/bill/exercise endpoints.
  Production fixes found by these tests: a wrong-side reduce-only order is now refused, open
  interest counts the larger side instead of double-counting matched longs and shorts, a late amend
  cannot rewrite an already-filled order, and the perp console serializes `u128` order IDs as
  strings. The pricer now has HTTP-source quorum and checkpoint-outage tests plus a NATS publish
  test; the market-data mark NATS test runs against an in-test broker; the control plane checks the
  expiry-calendar boundaries and options alerts, and the terminal gained pure helper tests for deep
  links, tick snapping, reduce-only Close and Add margin. The HA suite now also proves quorum-loss
  fail-closed writes and truncation of an isolated leader’s uncommitted tail on rejoin.

- **2026-12-09 — options family supervisor, discovery gate and listing lifecycle (#51b/#51c).**
  The operator now derives one `MarketDataRegistration` per option contract, keeps a
  discovery-only market-data service at one replica, supports a shard-pinned dynamic NATS
  prefix/stream base, validates `DiscoveryRegistered`/`DiscoveryReady` in
  `OptionLedgerService.status`, observes dynamically discovered symbols when the service has no
  static symbol list (so a discovery-only `MarketDataService` reports `Ready` instead of
  `feed not ready`), filters StatefulSet-owned pods for one-at-a-time voter rolls, and keeps
  worker pods out of the voter Service selector. `OptionExpiry`/`OptionSeries` status moves
  through `Trading → CloseOnly → Expired → Settling → Settled → Delisted`, with
  `OptionLedgerService.status.listings`. The options-ledger status adds contract-state counters,
  Prometheus adds `OptionsContractCloseOnly`/`OptionsContractUnsettled`, and option-ledger PVCs
  carry the selector labels used by `backup --kind option-ledger`. Live OrbStack validation:
  3/3 voters ready, the discovery-only market-data service reporting `Ready`, dynamic symbol `1/1`
  ready, registration recreate, voter restart, pause/resume, `Trading`/`CloseOnly`/`Settled`
  calendar statuses, a checksum-verified crd-only option backup (52 objects) and the five options
  Prometheus alerts. The chain-first terminal also placed an order through the live options cell.
- **2026-12-09 — options terminal polish (#52c).** Added the chain/chart workspace tabs, a
  contract candle chart and a live underlying-price line sampled from the pricer mark, a
  WebSocket contract book/tape (`/mdopt/ws`) with public BFF `/eapi/v1/depth|trades` fallback,
  and selected-row BBO patching. The chain is now windowed with a sticky header/strike column and
  ATM auto-scroll; a 500-strike surface updating each second stayed under the long-task threshold.
  The ticket gained an add-margin/collateral panel backed by the options-ledger bridge and the
  BFF `wallet_transfer` options branch, the Positions tab computes per-position leverage and
  offers Add margin, and the <768 px layout uses a floating Trade button plus a bottom sheet.
  The options ledger gained the read-only `risk_checkpoint:<underlying>` key (no wire/snapshot
  change) and the BFF mark fallback now uses its underlying price/`underlyingTsMs` when no pricer
  is configured, so the ledger-only QQQ cell drives the underlying tab. Live images: options
  ledger `arm64-v3`, BFF `arm64-v49`, terminal `arm64-v52`. `npm run build`, both Rust suites and
  the live QQQ/USD cell validate the slice.
- **2026-12-09 — chain-first options terminal (#52a/#52b).** Added the **Options** page to the
  React terminal: underlying/ATM-IV strip, expiry tabs, Around-ATM/strike-range filters, a
  two-sided call/put chain with ATM marker and tradeable-contract filtering, a contract/mark strip,
  Buy and Sell/Write limit ticket with TIF/post-only/reduce-only, margin mode/leverage,
  debounced `margin_quote`, account health, expiry payoff, durable 202 intent polling and
  positions/open orders/order history/exercise/settlement/transactions panels. Close pre-fills a
  reduce-only opposite side; cancel writes a replicated intent. The page is deep-linkable
  (`?view=options&underlying=…&expiry=…&contract=…`), nginx/Vite proxy `/options/v1/*`, and the BFF
  mark payload adds `underlyingPrice`/`underlyingTsMs`/`healthy`. At this point #52c (chart/book,
  500-strike virtualization, mobile sheet and the live QQQ/USD walkthrough) remained; it landed in
  the next entry.
- **2026-12-09 — options control-plane CRDs and `OptionLedgerService` (#51a).** Added
  `OptionUnderlying`, `OptionExpiry`, `OptionSeries`, `OptionsRiskPolicy` and
  `OptionLedgerService` to the `matching.io/v1` catalog (15 catalog CRDs), CRD YAML, RBAC, store,
  backup object export and manager API/GUI. The renderer resolves each `OptionSeries` through its
  expiry/underlying and a dedicated `TradingSymbol`/`SymbolShard`, validates unique
  contract/target/series and active single-symbol shards, writes `contracts.json` and
  `risk-policy.json`, and renders the options-ledger StatefulSet/Services/PDB/NetworkPolicy plus
  dispatcher/ingestor/bridge and per-contract expiry/risk workers. `options-ledger` gained
  `--bootstrap-risk-policy` and `bootstrap::BootstrapRiskPolicy`; `backup --kind option-ledger`
  selects the new cell labels. The manager exposes list/create/edit/delete/scale/upgrade/rollback,
  detail/manifests and `GET /api/v1/images?optionLedgerService=...`; the GUI has an **options**
  view. `deploy/options-qqq.yaml` is the QQQ/USD reference cell. Tests: renderer structure and
  reference-manifest parsing, CRD/catalog/backup selectors, API create/scale/upgrade/rollback and
  the GUI view; `k8s_control_plane` has 284 library tests and 8 CLI tests passing. At this point
  #51b (live family init/readiness, discovery-ready gate and drain/restart) and #51c
  (listing/expiry lifecycle statuses and alerts) remained; both landed in the next entry.
- **2026-12-09 — options expiry and risk-close workers (#50).** Added `options_ledger/src/expiry.rs`
  and the `options-expiry` binary: close-only cutoff, expiry halt, working-order cancellation,
  source-quorum settlement price with exact evidence, paged `SettleExpiryBatch` and optional
  delisting, driven from replicated contract status/settlement so a restart at any phase is
  idempotent. Added `src/risk_close.rs` and the `options-risk` binary: bounded `positions_page`
  sweep, current checkpoint-stress account health, stale-mark skip, working-order cancellation and
  a deterministic `LiquidateOptionPosition` decision. The ledger gained the frozen
  `OptionLiquidation` decision log, the `LiquidateOptionPosition` command, mark-to-market short PnL
  in `OptionAccountRisk`, an account-level close-only gate for new short risk, `positions_page` /
  `open_orders_by_contract` / liquidation reads, and the insurance/shortfall forced-close
  waterfall. The full-fill `filled_volume` terminal bug remains fixed; **wire and snapshot are now
  v2** (all options voters must upgrade together). Tests: `tests/workers.rs` covers close-only →
  halt/cancel → settlement across worker restarts and the stale-mark/one-shot risk close;
  `options_e2e` covers the exact waterfall, replay idempotence and snapshot persistence;
  `options_ledger` now has 41 library tests and 63 total tests. Docs/TODO/AGENTS updated; no commit.
- **2026-12-09 — options BFF and Binance-compatible REST API (#49).** Added the `order_system`
  options target (`product: "options"`, `optionsLedgerAddr`, `optionsContract`, `optionsTarget`,
  `optionsPricerAddr`, `marketDataAddr`, `optionsUnderlying`) with `options_flow.rs` reserving
  premium/stress IM through `PlaceOptionIntent` and returning the durable `202` handoff;
  `options_api.rs` serves native `/options/v1` contract/chain/mark/order/state/account/position/
  margin/quote/settlement/cancel-all reads and `eapi.rs` serves the signed `/eapi/v1` REST subset
  (`exchangeInfo`, depth/trades/klines/ticker/mark/index/openInterest/exerciseHistory,
  marginAccount/account, position, order POST-DELETE-GET, openOrders, historyOrders, userTrades,
  batchOrders, allOpenOrders, allOpenOrdersByUnderlying, commission, exerciseRecord, bill and
  listenKey) with HMAC-SHA256 auth, `recvWindow`, typed Binance errors and a per-minute
  request-weight budget (`X-MBX-USED-WEIGHT-1M`, `429` + `Retry-After`). Kline history delegates to
  the market-data service; mark/index use the pricer; depth/trades/ticker are projected from the
  engine's replicated book/event window. The options ledger gained a derived per-user order index
  (`orders:<user>:<limit>`, `open_orders:<user>:<limit>`) and JSON-safe 128-bit id strings (postcard
  unchanged). Fixed a full-fill accounting bug: the terminal transition re-read the pre-increment
  order and reset `filled_volume` to zero; `fill_order` now persists the incremented copy first.
  `options_order_entry_test` drives the real ledger → dispatcher → engine → ingestor round trip
  (sell→buy fill preserves premium/IM, a rejected amend keeps its hold, native and signed Binance
  routes agree); `order_system` has 93 tests passing. Remaining: #49c private user-data WebSocket;
  public `/market`/`/public` stream aliases belong to the market-data service.
- **2026-12-09 — off-ledger options pricer/risk service (#48).** Added `options_ledger/src/pricing.rs`
  (European Black-Scholes, bisection IV with discounted no-arbitrage bounds, Greeks) and
  `src/risk.rs` (contract terms/quotes, mid → IV → mark/Greeks, the QQQ/USD stress grid
  `spot ×{1−20%,1−10%,1,1+10%,1+20%}` × `vol +{0,10}pt` × `T/{T−1d}`, raw per-contract stress
  IM/MM, checkpoint builder, chain/surface models, underlying quorum/outlier/staleness and move
  guards). The `options-pricer` binary reads underlying/quote files or HTTP sources, verifies each
  contract against the ledger, publishes `SetRiskCheckpoint` with a monotonic epoch (refreshed at
  least every `--checkpoint-refresh-ms`/risk-age window), publishes `<prefix>.mark.<underlying>` on
  NATS, and serves `/v1/chain` (sorted by expiry/right/strike, bounded 1–500 rows with
  offset), `/v1/surface`, `/v1/mark/{underlying}`, `/health`, `/ready` and `/metrics`. Bid/ask IV
  are solved separately and exposed on the chain; a rewritten contract file is reloaded and
  re-verified on the next tick; an optional `--risk-policy-file` publishes the replicated
  `OptionRiskPolicy` (5× standard / 8× market maker) before checkpoints; NATS reconnects after a
  failed publish. The Docker image builds/copies `options-pricer`. Tests: six pricing unit tests
  (reference values, parity, IV round-trip, finite-difference Greeks, expiry, impossible prices),
  nine risk tests (IV/bid/ask stress evaluation, puts and calls, deep OTM stress, quote
  validation/staleness, checkpoint, chain paging/surfaces, quorum/outliers, move guard), seven
  binary tests (contract/policy files, file snapshot/checkpoint, stale-quote skipping, move-guard
  confirmation, HTTP chain/mark/surface filters and contract-file hashing) and `tests/pricer.rs` (ledger
  `OptionState` margin-quote parity, market-maker 8× eligibility and the stale-short block).
  `cargo test --locked`, fmt and Clippy pass.

- **2026-12-09 — market-data dynamic symbol discovery D0–D3 (#47a–#47d).** Added
  `market_data_system/src/discovery.rs` and `discovery_k8s.rs`: a versioned registration document
  with fail-closed validation and quarantine reasons; watched-file, NATS
  `md.discovery.<cell>.announce/probe/status` and Kubernetes `MarketDataRegistration` CR transports
  (CRs live in etcd and are listed read-only through the API server); a mutable symbol map with
  live feed/runtime creation, per-symbol cancellation and global-stop propagation; discovered
  symbols in the WS catalogue, `/info`, `/ready`, `/metrics` and `GET /discovery/status`. Static
  `--symbol` behaviour is unchanged; a discovery-only deployment is allowed and becomes ready after
  its first accepted registration. Dynamic TDengine history uses
  `HistoryControl::AddSymbol/RemoveSymbol`: child tables, per-symbol Lease add/release, seeding from
  `bar_state`/latest rows, a `bar_gaps` notice for the discovery window and retired-symbol reads in
  `/klines`/`/bars`. The `market-data-register` binary writes the CR and gates activation on
  `ready`/`history_ready` across every listed instance (`--retire` waits for retirement). The
  manager exposes `GET /api/v1/market-data-services/{name}/symbols` and a **live symbols** console
  tab. `k8s_control_plane` adds the CRD, the `spec.discovery.k8s` renderer (flags, token, RBAC,
  API-server egress), the shared lab Role and the console view. Tests:
  `market_data_system/tests/discovery.rs` covers file add/ready/stream/retire and re-register,
  duplicate/wire-version/identity-change quarantine, generation restarts, malformed-file retention,
  static/discovered coexistence, disabled status, symbol-limit enforcement and the Kubernetes list
  path against a mock API server;
  `tests/history.rs` covers dynamic add/bar materialization/retire and a full discovery-file →
  feed → TDengine → `/klines` path including retired reads; the lease module tests cover dynamic
  lease add/release/reacquire; the discovery module tests stale/grace retirement and history-ack
  refresh; the CLI tests cover CR update/version preservation and ready/retire gate polling. D4
  (durable/HA registry and ready quorum) remains.

- **2026-12-09 — WebSocket aggregate tier and byte budget (#18b).** Added cap tests for connection
  and per-connection stream limits and a large-frame test; extended `ws_soak` with configurable
  connection/subscription/queue limits, connect retry/stagger, service lifetime and chunked
  subscriptions. Results: 4,096 connections × 4 streams = 16,384 subscriptions, 1,141,186 frames,
  0 rejects/errors, 1,593,128 B queue peak at 6.5 cores; 16 × 1,024 = 16,384 subscriptions, 87,665
  frames, 425,184 B queue peak at 1.6 cores. 200-level depth frame 12,278 B; combined envelope
  12,317 B. The 4,096 × 1,024 product remains rejected by the 16,384 receiver budget. Recorded in
  [`docs/PERFORMANCE.md`](./PERFORMANCE.md#websocket-aggregate-tier-and-frame-byte-budget-18b-2026-12-09);
  the large-frame aggregate and slow-consumer `1013` stress follow-ups were closed by #18a on
  2026-12-15.

- **2026-12-09 — 1M-account gRPC soak (#41d).** Added `ledger/benches/grpc_accounts.rs` (feature
  `bench-support`), which restores the 1M-user / 2M-account-row / 1M-hold fixture into a fresh
  one-voter ledger and measures the gRPC read/write paths. Results: 1M `GetAccount` reads at
  p50 42.25 µs/p99 139.58 µs (one client, ~19.1k RPS) and p50 255.75 µs/p99 456.83 µs (eight
  clients, ~30.3k RPS); 100k sequential `Deposit` writes at p50 98-104 µs/p99 318-394 µs
  (~8.1k RPS). Snapshot 55.2 MiB; startup 0.57-0.95 s. Recorded in
  [`docs/ORDER_SYSTEM_BENCH.md`](./ORDER_SYSTEM_BENCH.md#1m-account-ledger-grpc-soak-41d-2026-12-09).

- **2026-12-09 — 1M-account restart and soak (#43d).** Added `ledger/benches/accounts.rs` (feature
  `bench-support`) and `LedgerStateMachine` benchmark helpers. The fixture creates 1,000,000 users,
  2,000,001 account rows, 1,000,000 holds and 2,000,000 applied commands, then writes a canonical
  snapshot, drops the state, and reopens it through `LedgerStateMachine::open` before a read/write
  soak. Results: 55.2 MiB snapshot, 287–363 ms encode+write+fsync, **381.8–420.8 ms restart**
  (read+CRC+decode+validate), 200k reads at p50 208 ns/p99 375–459 ns and 200k reserve/release
  writes at p50 208 ns/p99 459–625 ns; peak RSS 786 MiB after setup, 924–927 MiB during snapshot,
  and 1,025–1,177 MiB after restart. Post-restart/post-soak state is unchanged. Recorded in
  [`docs/PERFORMANCE.md`](./PERFORMANCE.md#ledger-1m-account-restart-and-soak-43d).

- **2026-12-08 — allocation-bounded console/read paths (#43b).** Added the 200-row read family:
  newest-first `orderbook_orders_page`/`..._by_owner`, stop pages, best-price
  `orderbook_bids`/`orderbook_asks`, `orderbook_order:<sequence>` for ownership checks,
  `orderbook_counts`, and the existing capped `orderbook_depth:N`. Each page clones at most 200
  orders; the full legacy reads remain diagnostic-only. The order BFF now fetches per-user pages
  for `/demo/api/state` (cache capped at 256 user/depth views) and side pages for
  `/demo/api/book` instead of cloning the full book; cancel/amend ownership uses the single-order
  read. `p0_bench read-page` on the 100k-order fixture measured p50 11.95 ms / p99 16.38 ms and
  308,766 bytes/poll for six bounded reads versus a 4.8 MB full response and 1.49 GiB peak RSS.
  The 1M-account fixture/soak followed as #43d (completed 2026-12-09); the engine page test covers
  a 500-order book.

- **2026-12-08 — perp router/ingestor scale (#46p).** `PerpIngestorSet` and `RouterSet` now run one
  tick loop per target behind a shared `--max-inflight` semaphore, so one target in its 5 s unbound
  grace holds one permit instead of stalling the 256-target chunk. The router honors
  `--page-limit` up to 1,000 (the 64-page clamp is gone), applies independent cells with
  `--cell-concurrency` (default 16), and reads one `bindings_page:<after>:<limit>` per cell to get
  both the retained binding page and its replicated watermark; local sequence→cell entries at or
  below the watermark are pruned in per-cell append order. `ApplyPerpEvents` carries
  `Arc<Vec<PerpEvent>>` and the single-cell ingestor builds one command per page, so unbound
  retries reuse the page; the postcard sequence shape is unchanged and a compatibility test pins
  it. Tests: the 100-target × 500-event routing fixture reports sub-millisecond p99 (about
  0.3–0.4 ms) at both 1 and 10 cells, and a 250 ms stalled target no longer delays later targets.
  All perp tests, clippy and fmt pass.

- **2026-12-08 — rollout invariants and acceptance automation (#11).** Extracted the shard rollout
  candidate decision from `rollout_shards` into the pure `decide_shard_rollout` over a
  `RolloutPod` view. Unit tests pin the terminating-pod gate, replacement-ready gate (with the
  new-container exception), non-running → non-leader → leader ordering, unsafe-pod skip without
  ending the roll, and the release-block/empty-stale cases. The acceptance harness now prunes the
  acceptance feed groups the manager adds to every market-data service during cleanup, probes the
  NATS MarketDataService through a Service port-forward (so the distroless history image does not
  need `curl`), sizes acceptance processes at 32Mi/25m for a shared single-node lab, and defaults to
  the current engine/history images. Added `.github/workflows/operator-acceptance.yml`, a nightly
  (and manual) `render` + full-matrix run on a self-hosted OrbStack runner. Live on OrbStack:
  `render` passed, and the full nine-phase matrix passed in 705s on `operator-v141`/engine
  `k8s-nats-arm64-v12` after the two harness fixes; all paused demo services were restored.

- **2026-12-08 — live 202-handoff and ledger zero-sum probe (#37c).** Added the `ledger-probe`
  binary and the per-request `wait_ms` placement override. The probe places a tiny far-from-market
  `eurusd` buy through the BFF with `wait_ms: 0` (the immediate 202 handoff), polls the durable
  intent until open, cancels it, and sums every user plus internal/clearing account row from
  `ledger-ha-console` to assert `Σ user + clearing = 0` per asset. It exposes
  `ledger_probe_handoff_ok`, `ledger_probe_zero_sum_ok`, `ledger_probe_asset_imbalance{asset}`,
  `ledger_probe_handoff_latency_ms`, `ledger_probe_last_run_timestamp_seconds` and related counters;
  `/live` is liveness and `/health` fails readiness until both checks pass. The
  `deploy/ledger-probe.yaml` Deployment/Service runs in `match-observability`, the `ledger-probe`
  Prometheus job scrapes it, and `LedgerProbeDown` (2 m), `LedgerHandoffProbeFailed` (5 m),
  `LedgerClearingImbalance` (1 m) and `LedgerProbeStale` (5 m) alert on failures. The
  ledger-order-entry test forces the positive timeout branch with `wait_ms: 50` and the dispatcher
  stopped. Live OrbStack: BFF `arm64-v45`, probe `arm64-v48`, handoff 202 + bind in 5 ms with the
  cancel verified, seven assets all zero, Prometheus target `up`, and the four new alerts loaded; a
  bad BFF/console `--once` run exits 1 with `handoffOk`/`zeroSumOk` false.

- **2026-12-08 — perp status/metrics, HTTP probes and SIGTERM drain (#46o).** `perp-ledger
  --status-addr` (env `PERP_STATUS_ADDR`) now serves read-only `/health`, `/ready` and `/metrics`:
  Raft term/log/local-and-cluster-committed/applied/snapshot/purged/leader/voters, quorum-ack and
  leader-contact age, state `seq`, accounts/holds/instruments/positions/orders/conditionals/
  decisions/bindings, pending outbox/leases, funding sweeps, insurance pools, liquidations, bridge
  pending/complete/failed, and the `SUBMIT_*`/`AWAIT_PENDING_*` counters. `/ready` requires a running
  core, a known leader and an applied state machine, so a leaderless or stopped node returns 503.
  Every perp binary now drains on SIGTERM as well as SIGINT; `perp-ledger` bounds the status/API/
  Raft-transport waits and logs its drain time. The renderer adds the status port (`apiPort + 2`),
  HTTP startup/readiness/liveness probes, Prometheus scrape annotations and the observability
  NetworkPolicy rule; the `match-perp-ledger` Prometheus job and six provisioned Grafana panels
  cover leader/readiness, pending outbox, positions, bridge pending, submit rate and state/outbox.
  The BFF read path already carries the client's observed sequence as `min_seq`, so the old
  `min_seq: 0` note was stale. Evidence: `perp_ledger/tests/status.rs` (health/ready/metrics,
  stopped-node 503, real-binary SIGTERM) and the renderer probe/annotation test. Live on OrbStack:
  operator `v141` rolled the three voters to `arm64-v23`; all three `/health` and `/ready` returned
  200, Prometheus scraped all three `up`, a follower delete logged `perp-ledger stopped in 252ms
  (raft 0ms)`, the replacement was Ready in 2s, and the v23 roll completed in ~31s. #46p is now
  complete; #46g product depth is the next perp slice.

- **2026-12-08 — perp HA stale-redirect fallback.** CI's `perp_ha` runs failed at the first write
  after a three-voter leader kill with a metadata-less `FailedPrecondition: not leader`. The cause
  was the client's one-shot redirect: a cached or hinted leader could lose leadership between the
  hint and the follow-up call, and `PerpLedgerClient::with_leader` returned that rejection instead
  of retrying the member set. It now clears the stale cache, falls back to the configured members,
  and retries both `FailedPrecondition` and transport errors for a 5 s election window with
  25→800 ms backoff. `cargo test --test perp_ha` passed 12 consecutive local runs; `perp_router_ha`
  passed three.

- **2026-12-08 — per-target ingestor Lease/HPA closed (#37b) and top-10 re-rank.** The spot-ledger
  ingestor owns a Kubernetes `coordination.k8s.io/v1` Lease (`ledger/src/lease.rs`: acquire, renew,
  release and takeover tests) and `LeasedLedger` gates event reads/cursor writes on it; the renderer
  emits the per-ingestor ServiceAccount/Role/RoleBinding and HPA (`ingestorMaxReplicas` default 3,
  CPU `ingestorCpuPercent` default 70). The live #37d matrix replaced a deleted ingestor at cursor
  `9407:0` with zero duplicate engine calls. The CPU-driven HPA scale evidence stays under #39b.
  The 2026-12-08 re-rank promotes #46o (perp status/metrics/SIGTERM), #37c (live 202-timeout and
  clearing-balance probes), #14a, #11, #20a, #7a-#7c, #46p and #13a into the top 10.

- **2026-12-08 — backup/verify/restore drill for all three Raft services (#45d).** One portable
  node-directory bundle in `match_engine::store::backup` (`raft-backup
  create|verify|restore`) now covers the engine, spot ledger and perp ledger because all three
  share the `log/` + `snapshot/` layout. The bundle records SHA-256 for `backup.json` and every data
  file; verification requires `SHA256SUMS` to cover exactly the manifest and data tree, and restore
  re-verifies before copying into a missing/empty scratch directory. Each service exposes the same
  logical digest JSON (`{hash,seq,counts}`): engine `/read state_hash` (Blake3 over postcard
  `StateMachineData`), spot `GetStateDigest` RPC / `ledger-cli state-digest`, perp `state_hash` read
  / `perp-cli state-digest`. Drill tests stop a populated node, capture the digest, create/verify the
  bundle, restore into a scratch root, boot a new node and assert full digest equality:
  `backup_and_restore_preserve_the_engine_state_digest` (engine, also checks
  `orderbook_sequence`), `backup_and_restore_preserve_the_ledger_state_digest` (deposit + intent +
  quarantined outbox + engine cursor; accounts/holds/outbox/cursor/sequence) and
  `backup_and_restore_preserve_the_perp_state_digest` (instrument + collateral + intent;
  accounts/positions/outbox/sequence). The control-plane `backup` command accepts
  `--kind shard|ledger|perp-ledger`, selects PVCs by the renderer labels
  (`matching.io/shard`, `app.kubernetes.io/name=match-ledger|match-perp-ledger` +
  `app.kubernetes.io/instance`), records `--state-digest @source.json`, and
  `backup-verify --state-digest @restored.json` compares it after a scratch boot. The shard bundle
  format and drill attestation stay compatible; the lab has no CSI snapshot driver, so the
  executable evidence is the file-level drill. See `docs/RAFT_BACKUP_RESTORE.md`.

- **2026-12-07 — perp services performance audit baseline.** Measured on this host with
  `cargo bench --bench positions` (1M positions, 122.1 MiB fixture) and a live empty-cell
  dispatcher probe: fill apply p50 **0.79 µs**, 10k-position funding chunk **7.2–7.6 ms**, bounded
  liquidation query **10.4 µs/100**, full `PerpState` clone **180 ms**, canonical encode **~197 ms**,
  derived-index rebuild **404–425 ms**, per-user `positions_view` **10.5 ms**, and **139 replicated
  dispatcher entries in 5 s** while idle. The apply math was not the bottleneck; the follow-ups
  became #46h–#46p (entries below) and the #46g product-depth residual is P2. Numbers are
  single-host and exclude the audit-time one-voter `walSync: false` profile.
- **2026-12-07 — roadmap cleanup and top-10 re-rank.** Moved every completed row/piece out of
  the active roadmap into History: #14b/#14c, #37a/#37e/#37f, #39a/#39d/#39e,
  #41b/#41e/#41f/#41g, #43a, #45c/#45e/#45f/#45g, #46b–#46e and #46h–#46k. The ranked queue
  held ten rows at that point (#14a, #11, #7a, #37d, #46g, #46f, #41a, #7b, #20a, #7c);
  #46f was completed later the same day and left the queue; #46l was promoted into the vacancy.
  The #46o–#46p audit follow-ups were promoted in later rounds and #46p closed on 2026-12-08.

- **2026-12-07 — engine-order ADL, bankruptcy-price auction, 100k drill and latency SLO (#46f).**
  `perp-liquidator` now submits `StartLiquidationAuction`. The ledger validates the same
  mark/sequence/health/volume contract, then creates reduce-only engine ADL counterparties at the
  bankruptcy price from a derived `(instrument, position side)` leveraged-PnL index before the
  liquidation IOC; any residual is paired with an insurance-vault backstop order owned by
  `BACKSTOP_USER`. The counterparty foregone profit absorbs the deficit, so a matched auction
  settles at current equity with no insurance draw. The liquidator sweeps unfilled auction orders
  through `risk_orders` + `CancelPerpIntent` after `--risk-order-ttl-ms` (default 60 s), and
  `perp-cli` exposes `liquidate --auction`, `risk-orders` and `backstop`. The simple
  `StartLiquidation` path remains the compatibility/test fallback. Perp wire/snapshot are **v8**;
  v7 snapshots load and every voter plus the dispatcher/ingestor/workers/BFF must upgrade together. Evidence:
  `liquidation_auction_pairs_engine_adl_before_the_book` runs the full dispatcher/ingestor path;
  `state::tests` cover long/short ADL pairing, backstop funding/cancel and the vault fill. The
  100k drill accepts 50,000 mixed auction decisions plus 50,000 ADL orders in ~0.24-0.29 s
  (p99 ~12-18 µs), or 100,000 all-long decisions with no counterparties in ~0.25 s (p99 ~6 µs); `PERP_SLO_CHECK=1 cargo bench
  --bench positions -- --check` enforces p99 ≤ 50 µs and drain ≤ 2 s.

- **2026-12-08 — live #37d matrix on OrbStack (HTTP-write guard, leader kill, ingestor restart).**
  Rolled ledger `arm64-v45` (then `arm64-v46` with the reconcile scheme fix), BFF `arm64-v43` and
  operator `operator-v140`, then set
  `SymbolShard.spec.httpWrites: false` on the four ledger-enforced shards (`fx-eu-01`, `fx-sup-01`,
  `me-btcusdt`, `me-perp-btcusdt`). Every engine container carries `MATCHENGINE_HTTP_WRITES=0`;
  JSON `/write` returns `403` on all three `me-btcusdt` pods while gRPC order entry still commits.
  A BFF place/fill/cancel on `btcusdt` moved 0.04 BTC and released the exact remaining hold. A
  graceful `ledger-ha-1` delete and a hard `ledger-ha-2` force-delete both preserved in-flight
  `PlaceIntent`s (a 0.02 BTC fill and a new resting maker), with `ledger-cli reconcile` clean and
  zero BFF/dispatcher/ingestor restarts. Deleting `ledger-ha-ingestor-11` plus two engine voters
  exercised reconnect: the new ingestor resumed at cursor 9407:0, stalled and reconnected through
  quorum loss, applied a 0.01 BTC fill and advanced to 9411:0; the earlier image roll logged the
  initial `EventsStatus` retry attempts 1 and 2 before starting at the tail. The matrix also found
  that `ledger-cli reconcile --engine http://...` dropped the scheme in `raft_addr_from_http`; the
  helper now strips `http://`/`https://` and one trailing slash, with unit coverage; the v46 roll
  re-ran `reconcile --engine http://...` against the live cell and it reported clean.

- **2026-12-08 — perp HA client rides out a slow post-election leader (#46g).**
  `PerpLedgerClient::with_leader` extended the metadata-less `FailedPrecondition`/`not leader`
  retry from five fixed passes (~250 ms) to a 2 s deadline with 25→800 ms backoff, and
  `perp_ha::wait_leader` now requires the leader to observe itself before the test writes. This
  removes the CI flake where the first write after a three-voter leader kill reached the newly
  elected leader before it was writable; `cargo test --test perp_ha` passed ten consecutive local
  runs.

- **2026-12-08 — live three-voter perp HA and graceful leader kill (#46g).**
  Added `add_learner`, `change_membership`, `transfer_leader` and a local `cluster` read to
  `PerpLedgerClient` and `perp-cli`. Scaled the OrbStack perp ledger from one voter to three with
  `AddLearner`/`ChangeMembership`, verified the replicated membership on every pod, and rebuilt the
  cell fresh with `walSync: true`, `startAtOldest: false` and a matching fresh perp engine shard so
  no stale engine events hit the empty ledger. A **graceful** delete of the elected leader took the
  full 30 s PID-1 grace, the remaining voters elected a new leader, the replacement rejoined and
  became leader again, and the post-failover plus final smokes passed with `pending_outbox=0`,
  `holds=0` and no WAL errors. A force delete of a StatefulSet voter on the same local-path PVC is
  unsafe: the replacement starts before the old PID-1 process exits, two writers corrupt the WAL
  (`log record length changed`), so the lab uses graceful deletes. The live perp ledger is
  `arm64-v20` (wire 8, `walSync: true`, three voters) and the BFF is `arm64-v44`. Residual
  product-depth/scale: user-range shard routing, per-cell read budgets, D19 portfolio margin and
  compliance.

- **2026-12-08 — perp worker batching and publisher cadence (#46n).**
  `perp-funding` now defaults to a 10k-position chunk (the measured 10k chunk was 7.2-7.6 ms;
  the old 500 default made 2,000 entries per 1M-position epoch). `perp-liquidator` collects up
  to 128 `StartLiquidationAuction` decisions into one ledger `Batch` submission, reserving each
  decision's notional before the write and refunding it on a rejection, so the
  per-instrument/cell/notional caps stay exact. `trigger_once` batches up to 128
  `TriggerPerpConditional` commands per entry, caches one position read per user, and pages the
  triggerable sweep up to eight pages per pass. `perp-mark` splits the 1 s publisher from the
  trigger/checkpoint worker and the risk-snapshot task, so a slow ledger RPC or a
  256-conditional burst cannot delay the next mark tick. No wire/snapshot change. Evidence:
  the new 256-conditional pipeline test drains in two 128-command batches; the 100k-position drill
  reports decision p99 38.7 µs and drain 418.7 ms (limits 50 µs/2 s); the live v19 cell passed the
  smoke and published marks every second with `pending_outbox=0`.

- **2026-12-08 — perp ledger v18 recovery and stale cancel outbox (#46g).**
  The live perp cell was crash-looping on `arm64-v13` because operator v140 rendered
  `--snapshot-interval-ms`/`--max-snapshot-bytes`, which that image did not support. Built and
  applied `arm64-v14` (wire/snapshot 8), replayed the durable snapshot and restored
  `PerpLedgerService/perp-btcusdt` to Ready; the BFF smoke (deposit, limit/market fill, reduce-only
  close, withdraw) passed after a voter kill and force-delete/restart. The recovery check found a
  stuck Cancel outbox record with ~52M attempts: a full fill left `cancel_pending` set, the
  ingestor ignored a terminal `Rejected`, and the dispatcher ignored an engine
  `Rejected(OrderNotFound)`. Fixed all three (full fills retire Cancel/Amend records and release
  a pending amend's reserved delta, terminal rejections retire a pending cancel, terminal cancels
  are idempotent), added `perp-cli pending-outbox`/`order`/`cancel`, deployed `arm64-v19` and
  cleared the live record
  (`pending_outbox=0`, `outbox_leases=0`). `perp-mvp-k8s-smoke.sh` now accepts `PRICE`/`RUN_ID` so
  the smoke stays inside the live mark band and cannot reuse client keys. Remaining: live
  multi-voter scaling (`AddLearner`/`ChangeMembership`) and user-range/read budgets.

- **2026-12-08 — per-cell liquidation decision and notional budgets (#46g slice).**
  `perp-liquidator` keeps `--budget` as the per-instrument cap and adds `--cell-budget` for the
  whole scan plus `--notional-budget` for accepted quote notional. A rejected or illiquid
  candidate does not consume the notional budget; dry-run decisions do. The worker logs the
  per-scan decision/notional usage, and `notional_budget_is_optional_and_exact` covers the budget
  arithmetic.

- **2026-12-08 — dispatcher batch intent reads and concurrent target groups (#46m).**
  Added grpc `GetOrders` (1..=256 order ids, one state-lock acquisition) and used it for a claimed
  dispatcher page instead of one `GetOrder` per record. Engine `Batch` writes now run per target
  through `buffer_unordered(--target-concurrency, default 8)`; chunks for the same target remain
  sequential, so a dead target does not reorder that target's batches. A test with three
  accepted-but-silent targets and one live target binds the live order in one 5 s timeout instead
  of the ~15 s serial tail. `GetOrders` is an additive RPC; wire/snapshot versions are unchanged.

- **2026-12-08 — journaled batch apply removes the full-state clone (#41a).**
  `SettleBatch` and `ApplyEngineEvents` now apply in place with an undo journal of touched
  accounts, holds, orders, outbox records/leases, sequence bindings, terminal-index keys and
  seen-fill entries. Terminal/outbox pruning is deferred to commit, so a failed page rolls back
  every mutation without restoring arbitrary pruned history. A rollback test covers a terminal
  fill followed by an invalid event and asserts the canonical state and apply journal are clean;
  the new `apply_batch` bench at 445,002 orders/outbox allocates 15/12 allocations and 7.4/6.1 KiB
  for one `ApplyEngineEvents`/`SettleBatch` fill (~0.77-0.79 ms), replacing the ~1 GB clone.

- **2026-12-07 — per-user read path and BFF poll coalescing (#46l).**
  Added derived newest-first `(created_seq, id)` conditional and `(created_ms, id)` transfer
  indexes, rebuilt on snapshot load and pruned with the terminal windows. `GetUserState` returns
  account, positions, conditionals, transfers, mark and risk under one state lock in a single
  postcard RPC; `GetUserState` is additive (wire/snapshot stays v8). The BFF caches one user view
  for the 1 s poll interval and invalidates it when the client sees a newer ledger sequence, while
  `/state` now carries conditionals/transfers and the terminal's state poll no longer duplicates
  `/perp/positions`, `/wallet/transfers` or `/conditionals` (the wallet page uses the same state).
  At 1M positions `positions_view` measured ~2 µs, `user_state_view` sub-3 µs warm and 100
  sequential user-state polls ~70-90 µs (well under 1% of a one-second apply window); `/demo/api/wallet/transfers`
  returns the user's newest rows from the per-user index.

- **2026-12-07 — ingestor EventsStatus backoff and shard HTTP-write guard (#37d slice).**
  `GrpcEventSource::tail` retries the initial `EventsStatus` lookup with 100 ms → 2 s exponential
  backoff under `--events-status-timeout-ms` (default 10000), so a clearing ingestor started during
  an election or rolling Service does not exit. `SymbolShard.spec.httpWrites: false` renders
  `MATCHENGINE_HTTP_WRITES=0` on engine pods; the standalone perp shard sets it. Unit tests cover
  the retry helper, the renderer test covers the env, and `test_http_writes.rs` spawns the engine to
  prove HTTP Place is `403` while gRPC Place still commits.

- **2026-12-07 — cross-cell router survives a perp-cell leader kill (#46g slice).**
  `tests/perp_router_ha.rs` runs the D21 router over a single-voter maker cell and a three-voter
  taker cell, forces the router client to cache the taker leader through a follower redirect, then
  kills that leader after the taker binds. The router follows the new leader, applies both
  cross-cell clearing postings, continues with a second fill through the same client and leaves
  both cell cursors equal.

- **2026-12-07 — perp leader-aware client and three-voter leader-kill test (#46g slice).**
  `PerpLedgerClient` now caches a follower's `leader-addr` redirect, falls back across a member
  set (`connect_lazy_uris`), and sends the last applied sequence as `min_seq` so a lagging follower
  redirects instead of serving stale state. `tests/perp_ha.rs` starts three voters, kills the
  elected leader, and proves account reads, writes, `ClaimOutbox` and `SubmitBatch` continue
  through the new leader. A follower can briefly report `not leader` without leader metadata; the
  member loop retries the next voter.

- **2026-12-07 — bounded perp retention, dedupe and claims (#46i).** Terminal orders, conditionals
  and bridge transfers are capped at 100,000 each. Pruning an order removes its client key,
  engine-sequence binding, outbox records/leases and any shared triggered conditional; the highest
  pruned sequence is persisted as the snapshot **v7** `terminal_watermark`. v6 snapshots load
  through an explicit canonical shape and are pruned on open, so every perp voter must be upgraded
  together (the spot ledger is untouched). `seen_fills` is now a 262,144-event insertion ring plus a
  per-target cursor skip, and a derived per-target pending-outbox index serves claim/preview pages
  without collecting or sorting the whole outbox. Evidence: the new `benches/retention.rs` retains
  100k of 1M terminal orders (watermark 900k) and 262,144 of 1M seen fills, encoding 11.4 MiB;
  the retained reload is 26 ms while the 1M-cell upgrade load/trim is 0.85 s; a 100k pending backlog
  claims 128 records in 23.8 µs versus a 2.53 ms legacy scan/sort. `state::tests` cover the caps,
  client-key reuse after the window, the seen-fill ring and the v6 migration.

- **2026-12-07 — single-clone snapshots with time/cap policy (#46j).** `build_snapshot_inner` cloned
  the whole `PerpState` under the apply lock and then cloned it again before the blocking encoder;
  the second clone doubled snapshot CPU and peak memory. The state now moves into the encoder
  directly. The perp-ledger binary adds a periodic snapshot timer (`--snapshot-interval-ms`, default
  30 minutes, 0 disables; it skips nodes with no newly applied entries) and a configurable
  received-snapshot cap (`--max-snapshot-bytes`, default 256 MiB), exposed as
  `PerpLedgerService.spec.snapshotIntervalMs`/`maxSnapshotBytes` and passed to every voter. The
  1M-position bench now reports a 66 ms single clone (apply-lock hold), 190 ms canonical encode and a
  49.6 MiB body against the 256 MiB cap; a live 200 ms-interval probe wrote `snapshot/current.snap`
  after one applied instrument. The first clone remains the lock bound; COW/incremental snapshots are
  the next step if a lower stall is required. No wire/snapshot schema change.

- **2026-12-07 — idle dispatcher `AwaitPending` (#46k).** The perp dispatcher previously committed a
  replicated `ClaimOutbox` every 25 ms poll, even with an empty outbox (139 entries in a 5-second
  probe, roughly one snapshot per hour at 100k logs). `PerpLedgerClient::await_pending` now exposes
  the ledger's applied-sequence watch, and `PerpDispatcher` waits for a non-empty claimable preview
  before committing the lease (`--await-pending-ms`, default 1000, 0 disables; the server caps one
  wait at 5 s). An older ledger without the RPC disables the watch and falls back to the fixed poll.
  The dispatcher reports `await_waits`/`await_ready`/`await_timeouts`/`await_errors` at shutdown.
  Evidence: the same 5-second live probe now commits **0** entries (`await_waits=5`,
  `await_timeouts=4`), and `perp_e2e::idle_dispatcher_awaits_without_replicating_claims` runs three
  idle waits with an unchanged sequence, then places one intent and observes the watch wake the
  dispatcher and claim exactly one entry. No wire or snapshot change.

- **2026-12-07 — reduce-only reservation index (#46h).** Placement and amend previously called
  `reserved_reduce_volume`, which scanned every `OrderIntent` under the apply lock; because terminal
  orders are retained, the cost grew with lifetime orders (a comparable 1M-entry scan measures
  ~10.5 ms). The ledger now maintains a derived `reduce_reserved` map keyed by
  `(user, instrument, side)` over non-terminal reduce-only open volume. It is updated on place,
  conditional trigger, confirmed amend, fill and terminal, rebuilt on snapshot load and never
  serialized. Risk-increasing orders skip the reservation check entirely; reduce-only orders get an
  O(1) lookup with the amended order excluded. A rejected reduce-only fill is now validated before
  the order is mutated, so it cannot consume filled volume or change the reservation.
  `benches/reservations.rs` loads 1M orders and measures ~0.3 µs for a new reduce-only place and
  ~0.2 µs for an amend (200k: ~0.2/0.1 µs), i.e. no linear growth; `state::tests` cross-checks the index
  against the old scan after place/amend/fill/cancel/trigger and covers the atomic reject plus a late
  amend confirm after a full fill. No wire or snapshot change.

- **2026-12-07 — quarantined outbox bulk cleanup (#41e).** Terminal orders were already capped at
  100,000 by #43a, but a quarantined `Unknown` intent is non-terminal and held its full `OrderIntent`
  and hold forever; the only cleanup was a per-order console cancel or a cell wipe. The leader console
  now exposes `POST /console/api/ledger/prune-quarantined` (plus the **Prune** button in the ledger
  GUI): after the operator explicitly sets `engineAbsent: true`, it scans up to `maxOrders` (1..=10,000)
  unbound Submit quarantines, rejects them in batches of 128 via the existing `RejectOrder` command,
  releases their holds, and lets the terminal retention cap prune the rejected intents. The response
  returns `rejected`, `remainingUnbound`, `remainingBound` and `terminalOrders` so a script can loop
  until zero. Bound Submit/Cancel/Amend quarantines still require per-order rebind/cancel because the
  engine may hold the order. `/metrics` adds `ledger_outbox_quarantined_unbound` and
  `ledger_outbox_quarantined_bound`; `tests/status.rs` covers the refusal without `engineAbsent`, the
  bulk rejection, hold release and the rejected order view, and `state::tests` covers the terminal
  retry window. No wire or snapshot change: the action uses existing commands and state.

- **2026-12-07 — same-host follower redirect (#39e).** The ledger's Raft membership stores Raft
  addresses while the API/status listeners use separate ports. A follower redirect previously put
  the serving node's uniform API port on the leader's host, so a bare-metal 3-node cluster with API
  7100/7101/7102 and Raft 7200/7201/7202 redirected back to itself (`not leader`). Both ledgers now
  derive the leader API port as `raft_port - --api-port-offset`, defaulting to the local
  `raft - api` difference (1 Kubernetes 7101→7100, 100 for bare-metal 7200→7100; explicit 0 keeps the
  uniform fallback). The spot ledger console also derives the leader status port as
  `raft_port + --status-port-offset`, defaulting to the local status/Raft difference (1 Kubernetes,
  100 bare-metal 7200→7300).
  `cluster::same_host_follower_redirect_uses_per_node_api_ports` starts the same-host 3-voter layout,
  checks the raw redirect metadata names the leader's own API port, and proves `LedgerClient` follows
  it and commits. With offset 0 the test fails by advertising the follower's port. No wire or snapshot
  change; Kubernetes keeps the defaults.

- **2026-12-07 — ledger read-policy, group-commit and pipeline evidence (#39d/#41f/#41g).**
  `read_e2e` measured `read_index` at 6,419 reads/s (152/259 µs p50/p99) versus `local_lease`
  at 12,564 reads/s (78/97 µs) for leader reads, and follower reads at 5,856 versus 22,365
  reads/s; the binary defaults to `local_lease` with `read_index` as the documented clock-drift
  fallback. WAL group commit (`SubmitBatcher` plus `Raft::client_write_many`, up to 128
  commands per `Batch` entry and eight entries per write) measured 26.5–27.7k intents/s at
  C=512, 34.2k/s at C=1,024 and 46.8k/s at C=2,048 with every-append fsync, and `/metrics`
  exposes `ledger_submit_writes`/`_max_entries`/`_max_write_commands`. The applied-sequence
  watch cut in-process placement p50/p99 from ~41–43/47 ms to ~17–22/23–27 ms and fill p99
  from ~62–72 to ~42–46 ms; the first ingestor retry is 10 ms and the persistent event stream
  stays opt-in. See `docs/spot/LEDGER_PIPELINE_LATENCY.md`.

- **2026-12-07 — engine/ledger reconciliation (#45c).** Added the read-only `ListOrders` RPC
  (a compact `ReconcileOrder` projection with hold remaining), `ledger-cli reconcile --target
  <t> --engine <addr>`, and a pure deterministic `ledger::reconcile` report. It compares engine
  `orderbook_orders`/`orderbook_stops` with non-terminal intents by engine sequence, reporting
  orphan engine orders/stops, missing engine orders/stops, side/price/volume/stop/owner differences,
  hold mismatches and unbound intents; the CLI exits `1` when not clean. Tests cover a clean book,
  all seeded mismatch classes, deterministic JSON, the state projection and the follower redirect.
  The CLI reads the engine over the trusted gRPC API (port + 1000), so it also works inside a ledger
  pod whose NetworkPolicy admits engine gRPC but not engine HTTP. Live OrbStack check on target 12
  returned a clean report at `ledger_seq 98653`. Also fixed the ingestor standby busy-spin: a replica
  without the per-target Lease now sleeps for `idle_wait_ms` instead of returning immediately, which
  was burning ~430m CPU per standby pod; after rolling `arm64-v44` all six HPAs settled at one
  replica and ~1-4m CPU.

- **2026-12-07 — terminal-order retention cap (#43a).** The spot ledger now retains at most
  100,000 terminal orders. Terminal transitions feed a runtime `(updated_seq, order_id)` index;
  when it exceeds the cap by a 1,000-order slack batch, the oldest terminal orders are removed and
  their client-key, sequence and outbox bindings are dropped. The persisted `terminal_watermark`
  records the highest pruned sequence. Snapshot **v7** adds that field (v6/v5/v4 still load; a v6
  load prunes), `/metrics` exposes terminal count/watermark, and `state::tests` plus the v6 decoder
  test cover pruning, restart and migration. A retry after the retention window is a new intent;
  in-window retries still return the retained terminal order. Rolled `matchengine-ledger:arm64-v41`
  across the three-voter OrbStack cell; all voters are Ready and the leader's `current.snap` reports
  version 7 (`ledger_terminal_orders=48,847`, watermark 0 at that point).

- **2026-12-07 — `/events` long-poll admission (#14b).** Added a separate per-node
  `AdmissionControl` for `/events` long-polls (`--max-inflight-event-waits`, env
  `MATCHENGINE_MAX_INFLIGHT_EVENT_WAITS`, default 1024, 0 disables). Excess waiters get `429`;
  non-waiting pages never take a slot. `GET /events/admission` reports limit/in-flight/peak/
  admitted/rejected. The cluster test uses a one-slot node, proves the second waiter is rejected,
  a normal page still succeeds, and the admitted wait finishes.

- **2026-12-07 — manager CSP and cross-origin mutation guard (#14c).** The embedded GUI now
  renders a fresh `script-src` nonce and a strict CSP plus `nosniff`/`DENY`/`no-referrer`/
  `Permissions-Policy` headers. Manager mutations require an `Origin` matching `Host` (or no
  browser fetch metadata for CLI/probe clients); cross-site requests get `403`. The last inline
  `onclick` was replaced with a delegated listener. Tests cover the nonce/CSP body, the absence of
  inline handlers, and same-origin/cross-origin/CLI mutations.

- **2026-12-07 — perp hardening and conditional product path.** The mark trigger worker now
  reads JSON-safe `triggerable`/`decision` views, so a BFF-generated 128-bit conditional id no
  longer makes the read handler panic and the live TP/SL pass runs every tick. Position reservations
  block concurrent reduce-only over-close, a fill-side guard rejects a flip, a mark checkpoint
  sweeps out-of-band risk-increasing resting orders (never reduce-only), and an O(1) active
  liquidation index makes the 10k mass-crash drill practical. The BFF exposes conditional
  placement/list/cancel and `account_risk`; the terminal adds a conditional ticket, TP/SL editor,
  conditional tab and wallet funding/insurance/OI/margin-ratio/ADL panels; the public mark stream
  carries `openInterest`/`insuranceBalance`/`fundingEpoch`.

- **2026-12-07 — live perp mark and host-proxy egress.** `perp-mark` now selects live venues
  with `--venues` (`binance`, `okx`, `bybit`, `gate`) and routes Binance/OKX/Bybit through
  `--proxy`; Gate.io uses a direct client so it remains a fallback. The OrbStack perp manifest runs
  `--live --venues binance,gate --proxy http://host.docker.internal:11003`, with a small host relay
  bridging QuickQ's loopback proxy. The mark moved from the constant 60k mock to live ~46–47k with
  sources `[binance, gate]`; funding, checkpoints and the BFF gate follow. The demo book was repriced
  to 47k (user 2 crossed the spread once), and the terminal chart now autoscales to include the mark
  line and trims mark/index to two decimals. The liquidator gained `--retry-ms` (default 60s) after
  the live mark exposed a leftover mass-drill position at 52k: without book liquidity its IOC
  retried every second and produced ~565 decisions. The worker now runs `arm64-v11` with a 60s
  retry (one submission, then skips); this was the motivation for the #46f backstop/auction slice.

- **2026-12-07 — mark/index fan-out over NATS and public price history.** `perp-mark` now publishes
  the latest `MarkView` on `<prefix>.mark.<instrument>` (`--nats-url` + `--nats-subject-prefix`) on
  every tick; the HTTP `/v1/mark/{instrument}` API remains the synchronous fallback for the BFF,
  funding and liquidation workers. `market_data_system` subscribes with `--mark-nats` (HTTP `--mark-url` after three quiet poll intervals, then a `healthy=false` stale frame when neither
  transport is available), keeps the Binance `markPriceUpdate` `p`/`i` shape and the
  subscribe-time snapshot, and projects `/fapi/v1/premiumIndex`,
  `/fapi/v1/indexPriceKlines` (Binance `pair` parameter) and `/fapi/v1/markPriceKlines` (Binance `symbol`
  parameter). With `--history`, healthy ticks are
  written to the additive TDengine `price_ticks` super table (`mark`, `idx`, tag `symbol`) and
  aggregated at read time. The CRD `MarketDataMarkSource` gains `natsSubject`; a NATS-only source
  renders `--mark-nats` and no HTTP fallback. Tests cover the payload shape, REST projection,
  renderer args/policy, and exact 18-decimal OHLC from TDengine (skipped unless `TDENGINE_URL`).
  Live OrbStack check (2026-12-07): the shared terminal's `/md/ws` emitted `markPriceUpdate`
  `p=47306.6`, `i=47329.65`, `P=47329.65`; `/md/fapi/v1/premiumIndex` returned the same mark/index;
  `/fapi/v1/indexPriceKlines?pair=BTCUSDT` and `/fapi/v1/markPriceKlines` served bars from
  `price_ticks`, which recorded about one healthy tick per second.

- **2026-12-07 — perpetual order-flow simulator.** Added `scripts/perp-sim.py`, a host-side
  BFF client that reads the live mark from `/md/ready` (or `/v1/mark/1`), keeps a two-sided maker
  ladder around it and sends market orders from a taker user. Prices are quantized to 0.01 and stay
  inside the 5% band; the taker opens to `--max-position` then closes in `--size` steps, so the
  terminal shows a moving book with depth, a trade tape and maker/taker positions. It tops up perp
  collateral from spot via the BFF wallet transfer and cancels stale maker orders at startup. The
  first live run used two quotes; the depth run uses eight levels per side (16 resting orders) and
  refills only the filled top level.

- **2026-12-07 — full-close margin dust.** A live ledger rollout exposed an exact invariant failure on
  restart: a full close set the position margin to zero but released the proportional
  `margin * close_qty / old_abs`, whose intermediate truncation can be one or more raw units smaller
  than the claim. The remainder stayed in the user's `held` bucket with no hold or position margin to
  claim it. `apply_fill_to_order` now releases the whole `margin_after_funding` when `new_size` is
  zero, and `full_close_releases_the_entire_position_margin` reproduces the 18-decimal case. The lab
  snapshot was repaired offline (the dust was added back to the open position margins) before the
  fixed image rolled. This changes the state produced by a full-close entry, so it is not a
  mixed-version-safe roll: upgrade every perp-ledger voter together (or stop the group first).

- **2026-12-06 — #46c index/mark service and pre-trade gate.** Added
  `perp_ledger/src/mark.rs` (three-reference mark, source quorum/outlier/staleness/deviation guards,
  exact exchange parsers, deterministic trigger pass) and `perp-mark` (live Binance/OKX/Bybit or
  file/mock source, `/v1/mark/{instrument}`, coarse checkpoint, live `TriggerPerpConditional`
  worker). The BFF now reads `perpMarkAddr` and rejects risk-increasing perp placements on an
  unhealthy/stale mark or an out-of-band limit price before the ledger or engine write; reduce-only
  orders skip the gate. The mark stays off-ledger and normal placements/fills write no mark. The
  control-plane `OrderSystemTarget` carries the new field, the OrbStack perp manifest adds the
  `perp-btcusdt-mark` Deployment/Service, and `docs/perp/MARK_PRICE.md` records the formula, worked
  example and evidence.

- **2026-12-06 — #46f funding + liquidation/insurance/ADL MVP.** Added `perp-funding` (venue-rate
  funding with `8/N` normalization and a bounded resumable sweep) and `perp-liquidator` (mark-price
  partial-first proposals with deterministic decision ids). The ledger now accepts `StartLiquidation`
  (validated mark epoch/position sequence/health/volume, bankruptcy price, reduce-only IOC order and
  outbox in one apply) and `FundInsurance`; a liquidation fill settles at current equity (the
  decision-time bankruptcy adjusted for funding/margin changes before the fill) and runs the
  grouped insurance → ADL (profitable margin clawback ranked by leveraged PnL) → pro-rata socialized
  loss waterfall. Funding sweeps cover a margin-capped payer shortfall from the same waterfall at
  End. The demo starts both workers and the smoke settles a funding epoch; the risk pipeline test
  covers open → funding → mark drop → liquidation → ADL through the real dispatcher/ingestor. Wire is
  v7, snapshot is v7 (v6 snapshots load and prune terminal history). Evidence: funding/liquidation
  math tests, state tests (idempotency/conflicts, stale mark/sequence, bankruptcy surplus/deficit,
  insurance depletion → ADL, funding shortfall), the live pipeline waterfall test, `MVP_SMOKE=1`
  (limit+market+funding+reduce-only close) and the OrbStack drill (funding epochs 1–5; mark
  60000→54000; users 101/107 liquidated at a 52000 bid; user 102 ADL; insurance balanced; BFF
  price-band rejection at 60000 and acceptance at 54000).

- **2026-12-05 — perp dispatcher/ingestor vertical slice.** `perp-dispatcher` is now the sole
  engine writer for perp intents; `perp-ingestor` consumes the engine event log and applies ordered
  fills to the perp ledger. The BFF defaults perp targets to durable pending intents, and a new
  pipeline test proves place→dispatch→engine→ingest→long/short positions. The inline perp write
  remains only as the `orderEntry: "inline"` migration fallback. Next: position/margin core.
- **2026-12-05 — perpetual is the top build priority.** The ranked queue now starts with the
  perpetual critical path: #46e dispatcher/ingestor, #46d position/margin core, #46b spot
  escrow/bridge, #46c index/mark, #46f funding/liquidation, #46g perp product/control plane. The
  spot/ledger platform queue follows. Foundation and BFF dual-ledger work are landed; #46f stays
  gated by D4/D6/D8.
- **2026-12-06 — PerpLedgerService control plane + OrbStack integration.** Added the
  `PerpLedgerService` CRD/model/renderer/operator path: it references a dedicated perp
  `TradingSymbol`/`SymbolShard` and a spot `LedgerService`, renders the perp-ledger
  StatefulSet/Services/PDB/NetworkPolicy, an instrument bootstrap ConfigMap and
  dispatcher/ingestor/bridge Deployments, and rolls stale voters one at a time. The perp-ledger
  binary applies `--bootstrap-instruments` on the elected leader; the engine NetworkPolicy admits
  `match-perp-ledger` workers on gRPC, and the spot ledger policy admits the perp bridge. The
  manager exposes `/api/v1/perp-ledger-services` (+ detail/manifests/upgrade/images) and a
  **perpetual** GUI view. `k8s_control_plane/deploy/perp-btcusdt.yaml` deploys the full market
  (engine shard, NATS market data, perp ledger, BFF, terminal) in OrbStack; the live smoke
  (`USER_A=103 USER_B=104 SEED=1 scripts/perp-mvp-k8s-smoke.sh http://127.0.0.1:24310`) passed
  limit + market + reduce-only close + deposit/withdraw. The market-data NATS source now ignores
  the engine's pre-configuration symbol-0 reset, matching the JSONL feed.
- **2026-12-06 — perpetual trading terminal.** The React terminal now selects a
  `product: "perpetual"` target as a real perp UI: `PERP`/isolated header, 1–20x
  leverage, base-volume limit/market orders, reduce-only, a collateral wallet
  with deposit/withdraw and transfer states, a positions tab (size/entry/
  mark/margin/liq/uPnL), and pending-intent polling through
  `/demo/api/orders/{id}`. `vite.config.ts` accepts local upstream overrides; the
  MVP script starts a market-data WebSocket service so the terminal can run
  against the local stack. A pre-configuration symbol-0 reset snapshot is now
  ignored by the market-data feed instead of quarantining the symbol.
- **2026-12-06 — V1 order placing path.** Completed the demo order path: perp
  market orders now carry a reference price for the hold while the engine order
  has no price; the ticket has a Reduce-only toggle that closes/reduces without
  reserving new initial margin and refuses a flip; quote-volume perp tickets are
  rejected with a clear error (base volume only); stop/iceberg shapes are
  rejected before the dispatcher. The MVP smoke now covers limit buy/sell,
  market fill and a reduce-only flat close end to end.
- **2026-12-06 — perpetual V1 MVP.** Added `scripts/demo-perp-mvp.sh` and
  `docs/perp/PERPETUAL_MVP.md`: one command starts the spot ledger, perp ledger, BTC/USDT
  engine, perp dispatcher, ingestor, bridge worker and demo BFF. `MVP_SMOKE=1` drives
  the real APIs through spot funding → bridge deposit → resting/crossing perp orders →
  positions → bridge withdrawal. The BFF now exposes `/demo/api/wallet/transfer`,
  `/demo/api/wallet/transfers` and `/demo/api/perp/positions`; the order desk has a
  collateral wallet and perp positions panel. Added `perp-cli` for idempotent demo
  instrument configuration and account/position reads. Also fixed bridge transfer JSON
  reads to carry the u128 transfer id as a string (browser-safe).
- **2026-12-06 — spot escrow + collateral bridge worker (#46b).** Added a replicated
  `BridgeTransfer` table to the perp ledger (snapshot/wire v6): direction, staged progress,
  failure reason, timestamps and a pending index. `perp-bridge` runs the worker and an admin CLI
  (`deposit`/`withdraw`/`status`/`list`/`reconcile`); the spot side uses the existing
  `Withdraw`/`Deposit` commands against a reserved escrow user, with bridge external refs
  namespaced under the high bit so the spot ledger image/version is untouched. Every leg is
  idempotent (`DuplicateExternalRef` and repeated perp credit/debit are success), so a crash
  between the two spot commands or before the perp credit resumes without double-moving funds.
  Reconciliation records `spot_escrow`/`liability`/`backed`, logs stuck/failed transfers, and
  gates new non-reduce-only placements/amends/conditional triggers with `bridge_not_backed`
  until the escrow covers perp user collateral. `perp_bridge.rs` covers a full deposit/withdraw
  round trip, crash recovery after each spot leg, duplicate completion, a failed over-sized
  withdrawal and the under-backed risk gate.
- **2026-12-06 — perp TP/SL decisions and D21 router (#46e).** Added mark-triggered
  `PlacePerpConditional`/`CancelPerpConditional` with a per-instrument ordered trigger index,
  bounded `TriggerPerpConditional` decisions carrying `mark_epoch`/`mark`/`position_seq`, stale
  mark/position/not-crossed rejection, idempotent `decision_id` and a decision-driven outbox
  submit. Added target close-only gates, an append-only sequence→cell binding log and
  `ApplyPerpPostings` with a page-aligned cursor. `PerpRouter` consumes an engine stream once,
  keeps same-cell fills atomic and splits cross-cell fills into one idempotent posting per cell;
  its CLI is `perp-ingestor --cell id=ledger_addr`. Snapshot/wire bumped to v5. Tests cover
  place/trigger/cancel, duplicate decisions, stale inputs, snapshot round-trip, a dispatcher TP/SL
  e2e, a two-cell split with duplicate-posting skip, amend routing through the re-priced binding,
  expired-cursor close-only and unbound close-only. The live mark-trigger worker waits for #46c.
- **2026-12-06 — perp amend (#46e).** Added `AmendPerpIntent`/`ConfirmAmend`/`RejectAmend`, pending
  amend state, hold delta reserve/release, snapshot/wire v4 and the BFF ledger-only amend route.
  The dispatcher writes the engine amend and binds a re-priced sequence but deliberately leaves
  confirmation to the ingestor's replicated `Amended` event; that preserves old terms for a fill
  ordered before the event. Tests cover reserve/confirm/reject, event confirmation/sequence rebind,
  a dispatcher→engine→ingestor amend pipeline and the BFF pending amend. The next #46e remainder is
  TP/SL decisions and the D21 router.
- **2026-12-06 — perp dispatcher/ingestor hardening (#46e).** Added replicated perp outbox leases
  (`ClaimOutbox`, snapshot/wire v3, lease owner/expiry/attempts, target-filtered claim pages,
  renewal and expiry tests). The dispatcher now claims a page, groups records by engine target,
  coalesces each target group into one engine `Batch` (≤128 requests) and commits the resulting
  binds/rejects/cancels in one ledger `Batch`; duplicate replicas are safe. Rejected cancels now
  keep the resting order open and retire the cancel record. Added `PerpIngestorSet` and repeated
  `--ingest target=addr=engine_id=instrument` mappings so one process can poll many targets.
  Evidence: a two-target/two-engine pipeline runs through one dispatcher and one ingestor set
  (one engine batch per target), and `target_scale.rs` claims/binds 1,000 targets with 1,000
  per-target cursors in ~1 ms (debug). Next #46e remainder: perp amend, TP/SL decisions, D21 router.
- **2026-12-06 — amend confirm/ingest ordering (#45g).** `ConfirmAmend` is idempotent, so the
  dispatcher and the ingestor can both confirm one amend (or a delayed dispatcher retry can
  confirm after the event). The ingestor only confirms a `pending_amend` whose terms match the
  `Amended` event; if the dispatcher/BFF already confirmed that amend or a later one, the event is
  treated as already applied and only an engine identity change is bound. A rapid same-sequence
  amend burst therefore advances the cursor without `amend_mismatch` or a close-only gate. Unit
  tests cover two rapid same-sequence reductions, a newer confirmed reprice with a delayed bind,
  duplicate confirm, target status and cursor advancement. The replay driver's 0.6 s amend pause is
  no longer required for correctness (it remains harmless).
- **2026-12-06 — perp position/margin core (#46d).** The perp ledger moved to wire/snapshot v2
  and landed the isolated-margin lifecycle (hold→position margin, proportional release on partial
  close, flip/margin reset), entry/realized/unrealized PnL, liquidation price from the maintenance
  tier, separate long/short per-instrument liquidation indexes with nearest-first candidates,
  incremental OI/position counts, grouped insurance-pool registration and price-weighted funding
  sweeps (`BeginFundingSweep`/`SettleFundingChunk`/`EndFundingSweep`, deterministic user cursor,
  `chunk_id` idempotence, stale-epoch rejection, delta-only accrual). The BFF read surface adds
  risk, instrument risk, liquidation candidates, funding, funding-sweep and insurance keys. The
  new `cargo bench --bench positions` measured 1M positions: 301 ms index restore, 0.75 µs fill
  apply p50 / 1.13 µs p99, 5.18 ms per 10k-position funding chunk, 128 B/position. Next is #46e
  hardening; #46f owns liquidation execution, the funding schedule/premium producer and ADL.
- **2026-12-05 — order BFF serves spot and perp ledgers.** The BFF target schema gained
  `perpLedgerAddr`/`perpInstrument`/`perpTarget`; a perpetual target reserves perp margin via
  `PlacePerpIntent`, binds/rejects the engine sequence, and exposes the perp account, positions,
  mark and USDT collateral in the existing state/assets APIs. The spot path is unchanged. An e2e
  test runs a real perp ledger and engine through the BFF. The perp dispatcher/ingestor, TP/SL
  decisions, wallet transfer and control-plane renderer landed in later entries.
- **2026-12-05 — perp ledger foundation.** `perp_ledger/` now boots a separate OpenRaft
  `matchengine-perp-ledger` with wire/snapshot v1 (superseded by v2 on 2026-12-06), instruments,
  USDT collateral accounts/holds,
  idempotent bridge credit/debit, perp intents/outbox, ordered engine-event apply, mark
  checkpoints, gRPC write/read, snapshots/restart and CI coverage. Funding, liquidation/ADL and the control-plane CRD
  remain; the dispatcher/ingestor and bridge landed in later entries.
- **2026-12-05 — perpetual competitive review.** Binance, OKX, Bybit, Hyperliquid, dYdX and
  Deribit practices are recorded in [`docs/perp/PERPETUAL_INDUSTRY_NOTES.md`](./perp/PERPETUAL_INDUSTRY_NOTES.md):
  three-reference mark with price bands, `8/N` funding intervals, incremental liquidation with a
  bankruptcy/insurance/ADL waterfall, grouped insurance pools, notional risk tiers, and the
  portfolio-margin gap (D19). The transferable parts are folded into `PERPETUAL_DESIGN.md`.
- **2026-12-05 — D1 decided: separate perp ledger + bridge.** For a perp-first product with
  independent releases, the perp Raft group owns perp collateral, positions, orders/outbox,
  funding and insurance; the spot ledger is untouched and a reconciled bridge moves USDT. The
  unified ledger is the fallback only if D19 requires a unified spot+perp margin account. D11 is
  also decided: the perp ledger scales by user-ID range, aligned with the spot/order-system shards;
  the engine stays per symbol. Design: [`docs/perp/PERPETUAL_DESIGN.md`](./perp/PERPETUAL_DESIGN.md).
- **2026-12-05 — component version bump to `0.0.16`.** The engine, fuzz crate, market-data
  system, ledger, order system, control plane and trading terminal (Rust and npm) are all
  `0.0.16`; every `Cargo.lock` and `package-lock.json` was refreshed to match.
- **2026-12-04 — ledger submit coalescing and placement throughput (#41b).**
  The ledger API `Submit` handler now enqueues into a bounded 4,096-slot `mpsc`; one writer task
  drains up to 128 already-queued commands into a single `client_write(LedgerCommand::Batch)`, so
  one WAL append/fsync covers every write that arrived behind the in-flight one. Apply recurses
  through `LedgerState::apply`, so each sub-command keeps its own sequence and response and the
  gRPC server returns the sub-response. Wire envelope 6 appends `Batch` (snapshot 6 unchanged);
  only a new leader writes a `Batch`, so a followers-first roll is safe. `/metrics` exposes
  `ledger_submit_batches`/`ledger_submit_commands`; `tests/submit_batch.rs` proves 64 concurrent
  placements coalesce into <16 entries with per-caller sequence/response, and
  `state::tests::batch_applies_each_command_with_its_own_sequence` covers apply. Live gRPC
  `PlaceIntent` on the lab leader with every-append fsync: 61.6 / 1,889 / 5,047 / 8,010 intents/s
  at C=1/8/32/64 (C=64 +15% over one write per entry) and 16,258/s at C=256. In-cluster BFF
  placement (fortio, direct Service, IOC): 220/844/2,795/4,244/6,752 orders/s at C=1/8/32/64/128,
  8,907/s with two BFF replicas. The earlier 465 orders/s baseline was bounded by the starved
  single ingress controller (100m CPU request, ~800 rps on a trivial endpoint) plus the
  per-append fsync. Rolled ledger `arm64-v38`; design and measurements in
  `docs/QUEUE_OF_QUEUES.md` and `docs/ORDER_SYSTEM_BENCH.md`.

- **2026-12-04 — outbox quarantine gate, ledger readiness and cell reset.**
  A 128-concurrency placement burst exposed three faults. (1) The dispatcher quarantined any
  Pending record 100k ledger sequences behind the head, which destroyed ~325k healthy queued
  intents that no dispatcher had ever written; quarantine now requires a prior replicated claim
  (`ClaimOutbox` increments `OutboxRecord.attempts`, returned as the pre-claim count) and a
  never-claimed stale record is dispatched normally. (2) `/ready` required
  `applied >= last_log`, so a voter flapped unready whenever a write was in flight and the API
  Service and operator roll gate flapped with it; readiness is now a known leader plus an applied
  state machine (reads keep the `min_seq` barrier). (3) `Raft::new` replays the retained WAL
  before the status listener binds, and the 1 s liveness probe killed a voter mid-replay; voters
  now carry a 10-minute `/health` startup probe. The renderer/API also reject a whitespace-joined
  image reference, after a `LedgerService.spec.image` corrupted into three newline-joined
  digests produced `InvalidImageName` voters. The 445k-order / 325k-quarantined state made every
  `ApplyEngineEvents` page clone ~1 GB and pinned the apply lock, so the disposable cell was reset
  (StatefulSet + PVCs under a paused operator), reseeded (users 0-2 six assets, 9001 EUR/USD) and
  the BFF restarted to clear its pre-wipe `last_seq` read barrier. Rolled ledger `arm64-v39`,
  operator `v125`/`v126`; place → dispatch → cancel smoke test passes, 3/3 ready, 0 pending, 0
  quarantined. Follow-ups: #41a (copy-on-write batch apply), #41e (prune terminal/quarantined
  records), #41b (dispatcher batching). The dispatcher batching slice then rolled ledger
  `arm64-v40` and operator `v127` with `dispatcherBatchMax: 128`; the live drain measurements are
  in [`docs/ORDER_SYSTEM_BENCH.md`](./ORDER_SYSTEM_BENCH.md).

- **2026-12-04 — per-target ingestor Lease and HPA (#39a).**
  Added a Kubernetes `coordination.k8s.io/v1` Lease guard to the ingestor: each target's Deployment
  acquires `<cell>-ingestor-<target>` before reading pages, renews it every 5 s with a 15 s TTL,
  and a losing worker pauses instead of duplicating cursor work. The operator renders a per-cell
  ServiceAccount/Role/RoleBinding (`leases` get/create/update/patch), mounts the token only on
  ingestors, and renders one HPA per target Deployment (`minReplicas: 1`, `maxReplicas` from
  `ingestorMaxReplicas`, default 3; CPU `ingestorCpuPercent`, default 70). Ingestor Deployments omit
  `spec.replicas` so the HPA owns the scale. Rolled operator/manager `operator-v123` and ledger
  `arm64-v33`; all six targets show a Lease and HPA. Manual gbpusd scale to 2 left one holder and
  one paused standby; deleting the holder moved the Lease to the standby. Ledger and
  k8s-control-plane suites, clippy and fmt pass.

- **2026-12-04 — fleet archive coverage (#45f).**
  Deployed `k8s_control_plane/deploy/event-archives.yaml`: six per-target PVC/Deployment pairs and
  the additive engine NetworkPolicy, image `matchengine-events-bridge:arm64-v2`. All six archives
  report `lag_events 0` / `retention_gap 0` on `/metrics` and `/ready` 200. Prometheus now discovers
  six `match-events-archive` targets (all `up`) and loads the four archive alerts
  (`Down`, `RetentionGap`, `CursorLag`, `LineGrowthStalled`). A `gbpusd` pod restart resumed from
  the saved cursor (`6,892,891 -> 6,893,193`, 136 events, no gap); a live GBPUSD market buy was
  observed in the archive. The old `event-archive-eurusd` v1 Deployment was upgraded in place on
  the retained PVC.

- **2026-12-04 — borrowed exchange-style REST subset.**
  The order BFF now serves an unsigned, local Binance-style `/api/v3/*` subset (`order`,
  `openOrders`, `account`, `exchangeInfo`, `time`). It is a parameter/response adapter over the
  ledger-only path, not a Binance client: no outbound Binance calls, credentials or SDK. Query and
  cancel accept `orderId` or `origClientOrderId`; placement accepts the usual `newClientOrderId`,
  `quantity`/`quoteOrderQty`, stop/iceberg fields and `newOrderRespType=FULL`. Signed auth is
  tracked as #37g. The end-to-end test exercises place/query/cancel through this surface.

- **2026-12-04 — ledger-only order entry (#37f).**
  The order BFF now defaults to ledger-only mutation for targets with `ledgerAddr`: `place`,
  `cancel`, `amend` and batch reserve through the ledger, wait for the replicated bind/terminal
  state, and never submit the engine themselves. `--order-entry inline` (env
  `ORDER_ENTRY_MODE=inline`, or per-target `"orderEntry":"inline"`) is the migration fallback.
  The dispatcher now defaults to `--grace-ms 0` / `--poll-ms 25` and checks the local pending page
  before appending a replicated `ClaimOutbox`, so ledger-only entry is prompt without an idle Raft
  write stream. Added `order_system/src/ledger_order_entry_test.rs`, an end-to-end test with a real
  ledger, dispatcher and engine: one placement produces exactly one engine order, a duplicate
  client key returns the bound sequence without a second write, a same-price amend stays on the
  resting sequence, and a cancel is dispatched by the worker. It also covers the borrowed
  `/api/v3/*` place/query/cancel path. `order_system` 70 tests, ledger suite, clippy and fmt pass.
  Rolled `matchengine-ledger:arm64-v32` (voters 3/3, dispatcher `grace=0 poll=25ms`) and
  `matchengine-order-system:arm64-v33` (all six startup targets report `[ledger]`). Live GBPUSD:
  a borrowed `POST /api/v3/order` filled at 1.122, a resting 1.00 buy appeared in `openOrders`, and
  `DELETE /api/v3/order?origClientOrderId=live-2` removed it.

- **2026-12-04 — engine-write ownership decision (#37e).**
  Added `docs/ENGINE_WRITE_OWNERSHIP.md`: the order BFF will call only the ledger for mutations
  (`PlaceIntent`/`CancelIntent`/`AmendIntent`), the ledger outbox/dispatcher is the sole engine
  writer, and the BFF waits for the bound/terminal state or returns `202` with the intent location.
  The document records the handoff sequence, failure rules, rejected alternatives and the #37f
  implementation/acceptance plan. The existing inline BFF mutation path is migration-only; no BFF
  behavior changed in this decision step.

- **2026-12-04 — crash/eviction recovery matrix (#45e).**
  Added `docs/spot/LEDGER_RECOVERY_MATRIX.md` mapping each required case to its test and invariants.
  Extended `single_node` with a close-only/quarantine/lease restart test: after a snapshot and
  reopen, the gate, quarantined outbox, `Unknown` intent, hold, pending intent and replicated lease
  survive; another worker cannot claim the live lease and the owner can renew it. Strengthened
  `resync_e2e` with a second archive replay that leaves the cursor and state hash unchanged, and
  made the dispatcher recovery test explicitly simulate a crash after the engine write but before
  the bind (retained `intent:60` lookup, original sequence bound, no second engine order). The
  existing quarantine test now documents the engine-submission-eviction lookup-miss path. Ledger
  suite 48 lib + 7 single-node + dispatch/resync/ingest tests, clippy and fmt pass. No runtime
  rollout was needed.

- **2026-12-04 — durable/replicated outbox claim lease (#37a).**
  `ClaimOutbox` is now a Raft `LedgerCommand` instead of a leader-local mutation. The claim returns
  `LedgerOutcome::OutboxClaimed` plus the claimed records; outbox leases are part of
  `CanonicalState` and persist in snapshot v6, so a leader change or restart cannot hand the same
  record to another dispatcher before expiry. The internal wire envelope is now 5; v5 and v4
  snapshots still decode (with empty leases). Added a v6 snapshot lease round-trip test, a v5
  compatibility test, and a leader-transfer test proving another worker cannot reclaim a live lease
  while the owner can renew. Also recorded the engine-write ownership follow-ups (#37e/#37f) from the
  BFF-versus-outbox discussion. Ledger suite 48 lib tests plus integration tests, clippy and fmt
  pass. Built and rolled ledger `arm64-v31` and order-system `arm64-v31`: order entry was paused,
  ledger workers were drained, all three voters rolled to wire 5/snapshot 6, the BFF rolled, and
  workers were re-enabled; one full replay pass then completed with `http_errors=0` and no closed
  targets.

- **2026-12-04 — replay `target_closed` fix and ledger `arm64-v30` roll.**
  The continuous replay was failing because target 13 was close-only after an `UnknownSequence`
  ingest and because the BFF's engine-write/ledger-bind race could close an otherwise healthy
  target. `IngestConfig` now gives `UnknownSequence` a 5 s bind grace (CLI
  `--unknown-sequence-grace-ms`) before writing the close-only gate; a regression test proves the
  first rejection keeps the target open and an expired grace closes it. Built and rolled ledger
  `arm64-v30` across all three voters, six ingestors and the dispatcher. The replay driver now
  tracks each order id's real engine sequence from the BFF `Amended` event (not the amend request
  sequence) and pauses 0.6 s after amends so the ingestor does not lag a rapid amend burst. Three
  consecutive `replay-continuous.sh` passes completed with `http_errors=0` and target 13 stayed
  open. Targets 12 and 13 were repaired from their stale cursors and reopened; the residual
  confirm/ingest ordering gap for rapid amends is tracked as #45g.

- **2026-12-04 — roadmap cleanup and lab-first re-rank.**
  Removed the completed `#19`/`#19a` rows from the unsplit backlog and the completed `#45a`/`#45b`
  pieces from the active breakdown; their detail remains in History and git. Re-ranked the top 10 to
  contain only fully lab-verifiable (`Lab=yes`) pieces: `#37a`, `#45e`, `#45f`, `#39a`, `#11`,
  `#7a`, `#14a`, `#20a`, `#13a` and `#18a`. Demoted `#1a`–`#1e`, `#45c`, `#43a`, `#45d`, `#38a`
  and `#40a` to the production-gate tier with their P0/P1 severity unchanged; `#2`, `#8` and the
  blocked `#9`/`#10` are also gates. Next lab pieces: `#7b`, `#7c`, `#14c`, `#20b`,
  `#13b`, `#37b`, `#39b`, `#39d` and `#43b`.

- **2026-12-04 — OrbStack rollout of the trade-tape replay.**
  Built and loaded `matchengine-marketdata:history-arm64-v25` and
  `matchengine-trading-terminal:arm64-v12` (tarballs under `dist/images/`). Rolled all five
  `MarketDataService` CRs one at a time (`global-marketdata` first, then the four fast services) and
  the legacy terminal Deployment; every pod reports the new image and all five CRs are `Ready`.
  Verified end-to-end through the terminal proxy: `eurusd@trade` replayed 50 cached prints in
  ascending order with `snapshot:true`, a subsequent generated fill arrived as a live frame without
  the flag, and the temporary test orders left the book empty. `docs/RUNBOOK.md`,
  `trading_terminal/README.md` and `market_data_system/README.md` now reference the rolled tags.

- **2026-12-04 — terminal trade-tape replay on subscribe.**
  The market-data feed now keeps the last 50 fills per symbol in `SharedState`. A terminal-profile
  `<symbol>@trade` subscription replays them oldest first before live prints, using the normal
  public Binance trade shape plus `snapshot:true`; the fast single-symbol profile stays live-only,
  matching Binance's `@trade` stream. Binance exposes the equivalent recent-trades list through
  `trades.recent`/`GET /api/v3/trades` (oldest first, default 500, max 1000); the replay keeps that
  record shape and order with a fixed 50-print limit. The trading terminal and the test page now
  key each print by the stable Binance id `t`, so a replay/live overlap at the subscription
  boundary is shown once; the terminal also skips replayed prints when folding trades into its
  chart bars, because the chart is already seeded from history and live klines. New WS tests cover
  the 50-trade replay order, the live print after it, and the fast live-only path. Market-data
  104 lib + 33 history + 33 WS tests, clippy and fmt pass.

- **2026-12-04 — #19 review fixes and residual follow-ups.**
  The review in `docs/CODE_REVIEW.md` Part III found two important regressions in the #19 work and
  fixed them: pipelined `/klines`/`/bars` could exceed the `--max-history-queries` query
  admission bound (now every read-query future holds a `history_query_slots` permit), and
  default-range `last_ts` reused the 500 ms source cache, which could hide the newest bar while
  `X-Bar-Sealed-Through` was already fresh (now a fresh point lookup). It also fixed the unused
  global source probe on explicit ranges and the 500 ms empty-miss cache; the reuse test was split
  so cache reuse is deterministic. The #19a follow-up then closed the accepted low findings: held
  latest-value bytes reserve against `QueueBudget` and release on replacement, removal or abort;
  unsubscribe drops the receiver and held value before its control ack; cold retention probes are
  single-flight; the page/previous-close pair uses `try_join!`; and the deferred-vs-dropped metric
  meaning is documented in code and the README. The 60 s KEEP cache remains an accepted migration
  trade-off. New regressions cover held-value accounting, unsubscribe-with-pending,
  superseded-value release, cold-retention single-flight, and the final-value tests now avoid the
  1 s read gap. Market-data 104 lib + 33 history + 33 WS tests, clippy and fmt pass.

- **2026-12-03 — WebSocket final-value flush and history read-path coalescing (#19).**
  The terminal forwarder now holds one pending latest-value frame per subscription and flushes the
  newest payload at the conflation deadline or the next per-connection frame-budget refill instead
  of dropping it; a monotonic pending sequence prevents budget starvation across streams. Raw
  frames are written as `bytestring::ByteString` over the shared `Bytes` (no write copy), and
  subscribe-time depth/BBO/kline inputs are cloned under `SharedState` and JSON-encoded after the
  lock is released. `/klines` pipelines independent TDengine probes and reuses a short-lived
  `HistoryCatalog` snapshot (newest bar per interval, 500 ms, for source selection; empty miss,
  50 ms; verified retention, 60 s) with per-key single-flight for source probes; default-range
  `last_ts` remains a fresh point lookup so a newly written bar is not hidden. The range source
  probe lost its redundant `has_bars` call, and every read-query future takes a
  `--max-history-queries` slot so pipelining does not widen the TDengine bound. Regression tests
  cover the quiet-window flush, the budget-refill flush, two streams sharing a one-frame budget,
  concurrent subscribe/diff boundary, catalog coalescing/reuse/empty-miss expiry, and default-range
  freshness after a warm source probe.

- **2026-12-03 — OrbStack engine `v11` roll.**
  Built `matchengine-raft:k8s-nats-arm64-v11` with `market-data-nats` and rolled `fx-eu-01`,
  `fx-sup-01` and `me-btcusdt` one pod at a time (`fx-eu-02` remains Reserved). All nine engine
  pods are Ready on v11; the six desks report healthy engine state, ledger `v29` cursors are
  preserved (`12:53,952`, `13:6,728,197`), outbox pending/quarantine/lag are zero, and the eurusd
  archive remains live. v11 carries live-order submission pinning/terminal event-window retention,
  the `submission:<client_order_id>` read key and the follower-linearizer membership retry.

- **2026-12-03 — Retention metrics/alerts and fatal-ingest close-only (#45b).**
  Added `ledger_targets_close_only` to the ledger metrics and Prometheus scrape annotations to the
  `LedgerService` renderer/static manifests. Added a pod-discovered `match-ledger` scrape job and
  `LedgerNoLeader`/`LedgerTargetCloseOnly`/`LedgerOutboxQuarantined`/`LedgerOutboxLag` alert rules.
  Rolled operator `operator-v122` (annotations) and ledger `arm64-v29`, restored Prometheus, and
  verified all three `match-ledger` targets up. Live drill: closing EUR/USD fired
  `LedgerTargetCloseOnly` and reopening resolved it. The drill also exposed a real target-13 stall
  on an unbound legacy `Amended` event: v29 now ignores unbound lifecycle events (fills still
  block), and any fatal page error closes the target. Target 13 caught up to engine tail
  `6,728,197:0`, was reopened, and the alert resolved; outbox pending/lag returned to zero.

- **2026-12-03 — Durable event archive and `ledger-cli resync` (#45a).**
  Added `ledger/src/archive.rs`, a JSONL reader for the `events_bridge` archive that skips the
  ledger cursor and duplicate lines and converts through the live-ingestor validation. Added
  `ledger-cli resync --archive ... --target ... --engine-id ... [--after] [--batch] [--dry-run]`,
  which submits `ApplyEngineEvents` pages and stops on the first rejection. Added
  `match_engine/docker/events_bridge.Dockerfile` and
  `k8s_control_plane/deploy/event-archives.yaml` (PVC, `Recreate` Deployment, additive engine
  NetworkPolicy) plus runbook/README instructions. Tests: archive cursor/dedup/batch reader and a
  real ledger API resync through the CLI binary, and a forced-gap e2e: a real engine with a
  three-event window evicts the first archived event after the ledger applied it, then
  `ledger-cli resync` advances the cursor through the JSONL archive. Lab: deployed
  `event-archive-eurusd` (2 Gi PVC, one Running replica) and it caught up to eurusd `53,952:0`
  (15.9 MB JSONL); ledger `v29` carries `resync` and a dry-run parsed the live archive without
  moving the cursor. Fleet archive copies/continuity are tracked as #45f.

- **2026-12-03 — Queue reorganized into top-10 round-sized pieces.**
  Large parents `#1/#7/#13/#14/#18/#20/#37/#38/#39/#40/#41/#43/#45` were split into
  `#<parent><letter>` pieces with explicit completion criteria. The ranked queue now shows only the
  current top 10 pieces; already-round-sized items sit in the unsplit backlog and the full piece
  breakdown follows. `#45a` (archive resync) and `#45b` (retention metrics/alerts) are done;
  `#45c` is next. Re-rank after each round and close a parent only when all its pieces close.

- **2026-12-03 — Dispatcher retention monitor (#45).**
  The dispatcher now compares each target's replicated ledger cursor with the engine's
  `EventsStatus.oldest_event_id` every `--retention-interval-ms` (default 5 s; 0 disables) and
  submits a replicated close-only gate when the cursor is older. It re-publishes after 30 s if an
  operator reopens the target before the cursor is repaired. This covers a stopped ingestor that
  cannot observe `CursorExpired`. A real-engine/ledger e2e forces cursor `0:0`, asserts the target
  becomes close-only, and keeps the existing place/cancel/recovery paths green. Ledger suite 44
  lib + integration tests, fmt/clippy clean.

- **2026-12-03 — Engine submission retention and dispatcher auto-recovery (#45).**
  The engine now pins `SubmissionRecord`s for orders still resting in the book or parked as stops;
  only dead records are evicted once the map exceeds `MAX_SUBMISSIONS` plus 1/8 slack. Added
  `/read submission:<client_order_id>` returning the retained record or `null`. Before quarantining
  a stale Submit, the dispatcher performs a linearizable engine lookup and binds the original
  sequence without a second engine write; lookup errors remain retryable, and only a definite miss
  quarantines. Terminal records are also retained while their entry is still in the event window,
  so the lookup remains valid exactly while the terminal event can still be replayed; after that
  they follow the normal bounded eviction path. Tests: live-vs-dead eviction, terminal
  event-window retention and the new read key; a real-engine dispatch e2e recovers a stale Submit
  with exactly one engine order; engine 241 lib + 120 integration and the full ledger suite pass.

- **2026-12-03 — Active queue compacted; completed portions moved to History.**
  The ranked table now lists only remaining work. Completed detail already lives in the existing
  entries: #2 historical-bar live validation (`history-arm64-v23`), #37 gRPC enforcement and lab
  integration, #39 transport/HA/CRD work, #41 benchmark/tuning, #42 follower reads and #45
  gate/quarantine. Also consolidated here: generic Prometheus metric emission (#15); local PVC,
  `docker save`/`load` and signed-CRD backup validation (#9); E08 forced fallback (#10); the 4,096
  done-outbox cap and 1,000-event ingestor page (#43); and the decision that the Aeron Raft
  transport is not adopted (#30; `docs/TRANSPORTS.md` is historical).

- **2026-12-03 — Ingestor/dispatcher retention boundaries (#45, first slice).**
  Added a replicated close-only target gate (`SetTargetStatus`/`TargetClosed`) that the ingestor
  writes when `CursorExpired` proves the engine event window moved past its cursor; new
  `PlaceIntent`/`AmendIntent` commands reject while cancels continue. Added stale-outbox
  quarantine (`QuarantineOutbox`, `OutboxState::Quarantined`, order state `Unknown`, hold retained)
  at `--quarantine-after-seqs` (default 100,000, below the engine's 262,144-entry dedupe window),
  plus `ledger_outbox_pending`/`_quarantined`/`_oldest_lag_seqs` metrics and console target rows and
  actions. Snapshot v5 uses an explicit v4 decoder (postcard has no field defaults); the wire
  envelope stays 4 with appended command/outcome variants. Operator paths: `ledger-cli
  close-target/open-target`, console `target-status`, and rebind/cancel-intent for quarantined
  orders. Tests: state close-only/quarantine cases, ingestor cursor-expiry gate, gRPC target-status
  command, and dispatcher quarantine e2e. Live OrbStack: workers off, voters rolled followers-first
  from `arm64-v26` to `arm64-v27`, workers and BFF `arm64-v30` restarted; all six targets ingest,
  cursors 12 `53,952:0` and 13 `6,727,858:0` preserved, user 9001 balances exact. A live EUR/USD
  close-only attempt returned `409 target_closed` with no hold; after `open-target`, a 0.9 USD hold
  placed and released on cancel. A forced v5 snapshot then a leader pod delete restored from it
  (term 11, seq 73,408, all three voters ready) with the same cursors and balances. Quarantine is
  fail-closed, not automatic exactly-once: a durable engine client-order lookup and event
  archive/resync remain open.

- **2026-12-03 — Dispatcher rejection parity (#44) fixed.**
  The inline BFF already treated an application `Rejected` event as a failure, but the outbox
  dispatcher only checked `response.error`, which is unset for FOK/post-only place rejections and
  `amend_would_cross`. `dispatch::submit` now rejects a place when the response assigns a sequence
  and carries a `Rejected` event for it, and `dispatch::amend` rejects any rejected amend event
  before `ConfirmAmend`/bind. Added a unit test for the event predicates and extended
  `ledger/tests/dispatch_e2e.rs` with a FOK place and a crossing amend against the real
  engine/ledger; both intents finish rejected/unchanged with holds released and the outbox clean.
  Built and rolled ledger `arm64-v26`; BFF `arm64-v29` is unchanged.

- **2026-12-03 — Order-system placement benchmark and tuning.**
  Benchmarked every ticket shape through the ledger-enforced BFF on EUR/USD:
  single-order placement peaked around 335-420 orders/s at concurrency 8, with
  two synchronous ledger Raft writes (`PlaceIntent` + `BindOrder`) plus one
  engine entry per order; amend was the slowest shape and the standalone
  dispatcher added a duplicate engine entry on ~0.3 orders/order. The run also
  exposed a terminal-event/bind race for no-fill market/IOC orders (the ingestor
  ignored a `cancelled` event for a not-yet-bound sequence and the hold stuck).
  Implemented: no-fill terminal intents use `BindAndFinish` to record the engine
  sequence and release the hold in one ledger entry, and a retry that reaches an
  existing non-`PendingSubmit` intent returns the stored ledger state without a
  second engine write. The dispatcher defers new outbox records for 2 s and
  re-checks the outbox state, the ledger has a `BindOrders` batch command and the BFF a 64-order
  `POST /demo/api/orders/batch`, completed outbox history is capped at 4,096,
  the ingestor page default is 1,000, and `--wal-sync`/`--workers` are available
  as explicit knobs. Rolled ledger `arm64-v24`/`arm64-v25` (voters then
  workers) and BFF `arm64-v28`/`arm64-v29`. Post-tuning single-order C=32 moved from 157 to 213 orders/s
  (+36%) and p99 from 783 to 556 ms while engine entries/order fell from 1.31 to
  1.03; batch entry reached 2,745 orders/s at 4 concurrent batches and 4,326
  orders/s at 8, with no bind errors and no stuck holds after 4,000 single IOC
  plus 1,152 batch orders. Report and harness: `docs/ORDER_SYSTEM_BENCH.md`,
  `scripts/bench_order_system.py`.

- **2026-12-03 — OpenRaft 0.10.2 rolled out to the OrbStack lab.**
  Stop-the-world, because mixed 0.10.0/0.10.2 peers are unsupported: paused
  `OrderSystem/orders`, shut down all six symbols, paused `LedgerService/ledger-ha`
  (voters and workers to zero), scaled the operator to zero and patched the images
  while no engine was running. Engine shards moved to
  `matchengine-raft:k8s-nats-arm64-v10`, the ledger voters/ingestor/dispatcher to
  `matchengine-ledger:arm64-v21` and the BFF to
  `matchengine-order-system:arm64-v24`; `fx-eu-02` remains `Reserved` and only had
  its image metadata patched. The supervisor shard (`fx-sup-01`) keeps its pods
  after its last child symbol stops, so it was scaled to zero explicitly before the
  swap. Restored the operator, unpaused the ledger (`3/3` voters, leader elected),
  started all six symbols and unpaused the order system. Every shard is `Ready`, the
  ledger is `Ready 3/3` and the BFF is `Ready 1/1`; the books reopened at the
  pre-upgrade sequences (eurusd 23715, gbpusd 2860287, eurgbp 211, nzdusd 6, eurchf
  9, btcusdt 8832). A eurusd place/cancel smoke test settled end to end (rested
  23715, cancelled 23716, intent `cancelled` with the hold released). The
  pre-existing target-13 stall at `InsufficientHold` (event 6350755:1) was
  repaired later the same day; see the target-13 entry above.

- **2026-12-03 — Target-13 ledger stall repaired.**
  Two defects combined. A market buy reserved only at the last-trade protection
  price, so fills at 1.1/1.111 exceeded the hold; the ledger now funds a fill-time
  shortfall from the owner's available balance and rejects only when that balance
  is also short. Separately, the BFF and the outbox dispatcher bound an amended
  order to the amend request's own sequence instead of the identity in the
  engine's `Amended` event, so four buy-5-at-1.1 makers (2859947, 2860045,
  2860143, 2860241) had no ledger sequence for their fills. Fixed both binders
  to follow the `Amended` event (a same-price reduction keeps the resting
  sequence; a price move binds the new one) and rebound the four existing
  intents through the console action. Rolled the ledger from `arm64-v21` to
  `arm64-v22` (shortfall top-up) then `arm64-v23` (dispatcher amend identity)
  and the BFF to `arm64-v26`; target 13 caught up from `6350755:0` to the tail,
  all four makers and the original taker settled, and a depth-priced market-buy
  sweep plus a same-price amend/cancel test settled with the cursor current.
  The events after the catch-up were deduped cancel retries, not skipped fills.

- **2026-12-03 — OpenRaft 0.10.2 migration.**
  Upgraded the engine, ledger, order system, market-data service and fuzz crate from `0.10.0` to
  `0.10.2`, pinning `openraft`, `openraft-rt`, `openraft-rt-tokio` and the new `openraft-legacy`
  dependency exactly. The unary gRPC append mirror now uses the serde
  `openraft_legacy::network_v1::AppendEntriesResponse`; follower reads carry the separate no-op and
  committed log IDs required by the 0.10.2 linearizer. Updated the snapshot-cursor test to accept a
  follower that installs the snapshot and immediately applies the post-snapshot tail. Engine 359,
  ledger 55, order-system 58, market-data 162 and control-plane 270 tests pass, plus the 1.89 MSRV
  checks and the nightly fuzz check. A 0.10.0 release binary's snapshot + WAL re-opened under 0.10.2
  and served the recovered book. This is a coordinated cluster upgrade; mixed 0.10.0/0.10.2
  followers are not supported.

- **2026-12-03 — Archify diagrams refreshed at HEAD.**
  Updated the five tracked `docs/*.html` Archify artifacts against revision
  `8ed6108`: the Kubernetes diagram now covers LedgerService, the embedded
  ledger console, six ledger targets and order-system start/pause; the
  order/clearing diagram records all six ledger-enforced targets while keeping
  clearing/projector design-only; the engine and thread diagrams record wire
  v7, follower-linearizable reads and EventService; the historical-bars diagram
  was regenerated at the current revision. The runtime topology was rebuilt from the
  older four-node candidate as a three-voter cluster (quorum 2/3, fsync-every-append)
  and checked in as `docs/matchengine-raft-runtime.html`, replacing the four-voter
  `docs/matchengine-raft-runtime.png`. The matching PNG exports were regenerated
  from the final HTML through the Viewer's own PNG export; the architecture export is
  `docs/matchengine-raft-architecture.png`. All finalize validate/deliver/check/
  browser-check gates passed; visual route review remains advisory.

- **2026-12-03 — Order-system start/pause in the control plane.**
  Added `POST /api/v1/order-systems/{name}/start` and `/pause`. Pause scales
  the stateless order shards to zero and drops the HPA; start clears
  `spec.paused`, restores the configured replica floor/HPA and is reflected as
  `OrderSystem.status.phase=Disabled` or `Ready`. Upgrades remain refused while
  paused. The **order systems** GUI rows now show **start**/**pause** next to
  **upgrade** (upgrade disabled while paused). Live `operator-v121`; the orders
  cell was started from the new action and is `Ready 1/1`, the ledger console
  is 200, and the external Python load client has stopped (0 order POSTs).
  Control-plane suite 270 tests.

- **2026-12-03 — Ledger scaling design and #43.**
  Added `docs/LEDGER_SCALING.md`, comparing TiKV's disk-backed Regions,
  RocksDB/raftdb, PD scheduling, MVCC/2PC and SST snapshots with the current
  in-memory maps and full-state snapshots. It documents the durable-state
  options (RocksDB under the existing Raft vs TiKV/TiDB as the system of record
  with a stateless ledger), cross-Region 2PC and hot-account tradeoffs,
  retention/admission, snapshot/WAL guardrails and a phased migration. Tracked
  as P1 #43 at rank 7; related work remains #41 (apply/RPC performance) and
  #38/#39 (projection and HA).

- **2026-12-03 — Ledger OOM/503 recovery and memory floor.**
  A sustained `Python-urllib/3.9` order-entry client drove the ledger past
  ~210k replicated commands. The 512 MiB voter limit OOMed during startup WAL
  replay; all three voters entered `CrashLoopBackOff`, the pinned console
  Service had no ready endpoint, and the console returned 503. The lab cell was
  reset (disposable state), the `LedgerService` voter budget was raised to
  1 GiB request / 4 GiB limit (also the renderer and manifest default), the
  recovery steps were added to `docs/RUNBOOK.md`, and `ledger/README.md` now
  explains snapshot+WAL startup memory sizing. The ledger cell was reset to a
  clean disposable state (`seq 9`, no orders or holds, user 1 reseeded); the
  console is back at 200 with `3/3` voters. The order desk is intentionally
  paused (`OrderSystem` paused) because the external Python load client was
  still issuing ~6 orders/s; the client must be stopped before unpausing the
  BFF or it will flood the fresh cell again. Control plane is
  `operator-v120`.

- **2026-12-02 — Ledger operational console and amend-rejection repair.**
  The ledger status listener now serves an embedded `/console/` WebUI and JSON
  API alongside `/health`, `/ready` and `/metrics`: node and cluster snapshots
  with peer status, Raft term/log/applied/snapshot/replication, account rows,
  order intents, holds, outbox records and per-target ingestion cursors.
  Guarded actions cover leadership transfer (forwarded to the current leader),
  local snapshot, local log purge, order-sequence rebind and ledger-hold
  release. `LedgerService.spec.consoleHost` renders an Ingress to a pinned
  `ledger-ha-console` Service (pod 0) so consecutive browser requests describe
  the same node; the service also exposes the status port, and the
  NetworkPolicy admits `ingress-nginx`. The live lab console is
  `http://ledger.match-eu-1.example/console/`. The Ledger and Orders tabs had
  been missing their checked-tab panel rules, so they rendered nothing; the
  selectors and asset no-store headers were added in v17. The Accounts panel
  now hides `external`/`fee`/`suspense` rows by default behind an **Internal
  accounts** toggle and documents that `external` is the deposit/withdrawal
  boundary, not a user. The console's rebind action
  repaired the order intent corrupted by the earlier rejected-amend path
  (target 13, sequence 2711963 -> 2711962), after which a direct engine cancel
  released its 1 GBP hold. The BFF now detects a rejected amend event instead
  of confirming the amended terms, so a rejected amend leaves the live order
  and hold untouched. The ingestor now ignores unbound cancelled/expired
  lifecycle events, which let the last BTC/USDT legacy book (20 pre-intent
  orders) be cleared without stalling target 11, and the console released the
  final dangling 0.5006 USDT hold. Live ledger `arm64-v20`, BFF `arm64-v23`,
  control plane `operator-v121`; ledger suite 55 tests, order-system suite 58
  tests, control-plane suite 269 tests.

- **2026-12-02 — All desk symbols ledger-enforced and cancel dispatch deduped.**
  The live OrbStack `OrderSystem/orders` now sets `requireLedger: true` and
  carries `ledgerAddr`/`ledgerTarget` on every target: btcusdt 11, eurusd 12,
  gbpusd 13, eurgbp 14, nzdusd 15 and eurchf 16. The disabled audusd/usdjpy
  deployments were removed from the target list until their engines exist.
  `scripts/cancel-engine-orders.py` cleared the pre-intent books (11,031
  eurusd, 3,862 gbpusd and the smaller books) before each ingestor started at
  the engine tail; user 1 was seeded with every desk asset and all six targets
  now reject insufficient funds before the engine write. Cancel and amend
  dedupe keys are shared by the inline BFF and the standalone outbox
  dispatcher, so the recovery worker's duplicate attempt is deduped by the
  engine instead of emitting a second cancel. The ledger ingestor
  treats a rejection for an already-terminal order as a no-op instead of
  stalling the target forever, keeps a live order open when the engine rejects
  a cancel/amend, and resolves an amended event by its new sequence when the
  inline BFF has already moved the mapping. The BFF uses the ledger intent's
  current terms for cancels and amends, so a stale UI price cannot poison the
  engine key, and a rejected placement releases its hold without binding the
  sequence. Live BFF `arm64-v21`/ledger `arm64-v13`; order-system suite 58
  tests, ledger suite 54 tests, control-plane suite 269 tests.

- **2026-12-02 — Trading-terminal cancel/amend correctness.**
  Cancel and amend dedupe keys now include the order identity the caller is
  acting on. A prior cancel at a stale price used `cancel:<sequence>` and the
  engine replayed that rejection forever; the key now includes side and raw
  price. Amend now includes side, current price, sequence, ledger intent and
  the requested terms, so a corrected retry after a stale-price rejection is a
  new request while an identical retry still dedupes. The BFF state display is
  newest-sequence-first before the 200-row cap; a price/volume-increasing amend
  re-inserts under a new sequence and previously disappeared from the first-200
  window. The terminal surfaces rejected cancel/amend events in the warning
  banner instead of closing silently. Live: BFF `arm64-v18`, terminal
  `arm64-v10`; a wrong-price amend rejected, the corrected retry amended, and
  the new sequence appeared at the top; a BTC/USDT ledger amend moved the hold
  and cancelled cleanly. Order-system suite 58 tests, terminal type-check
  clean.

- **2026-12-02 — LedgerService CRD and control-plane management.**
  Added the ninth `matching.io/v1` kind, `LedgerService`, with the manager API
  (`GET/POST /api/v1/ledger-services`, detail, manifests, scale, upgrade and
  `GET /api/v1/images?ledgerService=`), a **ledger** GUI view, CRD/backup/RBAC plumbing and a
  deterministic renderer. The operator applies the voter StatefulSet (one PVC per voter), API and
  headless Services, PDB, production-safe NetworkPolicy, one ingestor per target and one dispatcher;
  it writes phase/ready/leader/term/seq status and rolls stale voters one at a time, followers
  first. The adopted OrbStack cell is `ledger-ha` (`ledger-service.yaml`, `instancePrefix: ledger`):
  status Ready 3/3, leader `ledger-ha-0`, seq 95, account `BTC 16.00001` preserved; the manual
  ingestor/dispatcher were removed and the duplicate dispatcher churn from the first adoption pass
  was fixed by scoping rollout pods to the StatefulSet owner. Control-plane tests 266, fmt/clippy
  clean; manager/operator image `operator-v115`.

- **2026-12-02 — Engine #42 leader read offload and follower reads.**
  Added gRPC `ReadLinearizable` and a leader-only `GetLinearizer`; a follower fetches the leader's
  linearizer, waits for its local applied state, then serves the value without a leader data read.
  The same anchor lets a follower serve `EventService.StreamEvents` from its local event window.
  gRPC `Read` now accepts `min_applied_index` and serializes JSON after releasing the state-machine
  lock. The order BFF prefers a non-leader `engineMembers` address for periodic state/book polls
  and passes its last successful write index; a follower that cannot apply the barrier in 2s is
  bypassed in favour of the leader. The ledger ingestor may point at a follower (an older node's
  `failed_precondition` still triggers the leader reconnect). Tests: 3-voter gRPC follower read,
  follower event stream and leader-anchor counters; 3-voter BFF read-member write/barrier test.
  The same policy is implemented on the ledger service: every query RPC accepts `min_seq`, the
  client tracks the `seq` watermark from writes/account views, and `LedgerReadMode::PreferFollower`
  lets the BFF serve balances from the configured voter with a leader redirect only on a barrier
  miss; order status and cancel/amend sequence resolution stay leader-pinned. A 3-voter test reads a
  follower after the leader and another voter stop. Ledger suite 50 tests. Live OrbStack: engine
  `k8s-nats-arm64-v9` (all active shards), ledger `arm64-v10` (3/3 plus workers) and BFF `arm64-v15`
  rolled; a BTC/USDT buy placed and cancelled through the BFF moved the ledger hold and released it,
  and the BFF held a follower engine gRPC connection plus a separate ledger Service read
  connection. Benchmarking the state-poll load remains open.

- **2026-12-02 — Ledger #37 dispatcher claim/lease and leader-aware ingestion.**
  Added a leader-only `ClaimOutbox` RPC and a `LedgerClient` redirect path. The dispatcher claims a
  page with a short advisory lease (`--worker-id`, `--lease-ms`), renews its own claim, and leaves a
  crashed replica's records reclaimable after expiry; leases are process-local and excluded from the
  canonical snapshot so a failover never carries a stale claim. The claim is scoped to the worker's
  `--engine` targets and falls back to `PendingOutbox` during a rolling upgrade. Two dispatcher
  replicas now share one pending record exactly once in `dispatch_e2e`, and the single-node suite
  covers exclusivity, renewal, target scoping and expiry. The gRPC ingestor now asks the engine's
  `NodeStatus` for the new leader on `failed_precondition`/`unavailable` and reconnects before
  retrying a page. Ledger suite 48 tests, fmt/clippy clean. Built `matchengine-ledger:arm64-v9` and
  rolled all three voters (OnDelete, waiting for each replacement) plus the ingestor/dispatcher;
  `BTC 16.00001`, `seq 90` survived, and the dispatcher recovered from a cached deleted leader by
  falling back to the Service.

- **2026-12-02 — Ledger #39 production NetworkPolicy and rolling restart.**
  Split the ledger cell NetworkPolicy into a production-safe base with no broad node CIDR and an
  OrbStack-only `ledger-ha-lab.yaml` overlay; the base now admits the monitoring namespace to the
  status listener (7102). Applied both live and kept all three `/ready` probes green. Added
  `rolling_restart_keeps_the_cluster_writable` and
  `partitioned_leader_steps_down_and_rejoins` to `ledger/tests/cluster.rs`: the first restarts both
  followers and the leader on their old Raft addresses, writes through every window and asserts all
  voters converge; the second isolates the leader in both directions, has the two followers elect
  and commit, then heals the partition and requires the old leader to rejoin as a follower and catch
  up. Ledger suite: 46 tests, fmt/clippy clean. Remaining #39: stateless-tier HPA
  (the dispatcher now has #37's advisory claim/lease; the ingestor needs a per-target lease) and DB
  failover (needs the #38 projector).

- **2026-12-02 — Ledger #39 admin RPCs, status listener, 5-voter and quorum evidence.**
  Added gRPC `Init`/`AddLearner`/`ChangeMembership`/`TransferLeader` (plus the peer
  `TransferLeader` RPC) and the matching `ledger-cli` commands; added the optional `--status-addr`
  listener with `/health`, `/ready` and `/metrics` (Raft term/log/applied/snapshot/leader/voters/
  state plus `ledger_seq` and balance-row/hold/order/outbox counts) and switched the `ledger-ha`
  probes from TCP to HTTP. Added the `min_seq` read barrier and a follower→leader client redirect
  test. Built `matchengine-ledger:arm64-v5` and rolled all three `ledger-ha` voters one at a time
  with `OnDelete`; every voter reported ready and the account survived (`BTC 16`, `seq 8`).
  Added `k8s_control_plane/deploy/ledger-ha5.yaml` (five voters, ports 7200/7201/7202, PDB 3) and
  validated 5/5 bootstrap and a live `transfer-leader` from voter 0 to 3; the optional cell was then
  removed to save lab resources. Added cluster tests for quorum-loss
  fail-closed/recovery and an injected uncommitted WAL tail that must be truncated by the committed
  entry. Ledger suite: 44 tests, fmt/clippy clean. The OrbStack lab then moved to 3-voter groups to
  save resources: every `SymbolShard` is `spec.replicas: 3` (members 3, Ready, `walFsync: every`),
  the 5-voter ledger cell and its PVCs were deleted, and the 3-voter `ledger-ha` was rolled to
  `arm64-v6` with the status counters while preserving `BTC 16`, `seq 8`. Rebuilt the BFF as
  `matchengine-order-system:arm64-v14`, moved the `btcusdt` target to
  `ledger-ha.match-eu-1.svc.cluster.local:7100`, and moved the ingestor/dispatcher into
  `ledger-ha.yaml`; verified ledger-backed place/cancel holds and a fresh maker/taker fill, then
  deleted the single-voter `ledger` Deployment, Service, PVC and `ledger.yaml`.
  Remaining #39 at that point: the production node/CNI NetworkPolicy overlay, HPA on stateless tiers
  and partition/rolling-restart/DB-failover drills; the first two were closed in the next entry.

- **2026-12-02 — Three-voter ledger HA StatefulSet and leader-aware redirects (#39).**
  Added `k8s_control_plane/deploy/ledger-ha.yaml`: a three-voter `ledger-ha` StatefulSet on ports
  7100/7101 with one PVC per voter, `podManagementPolicy: Parallel`, retained PVCs, a headless
  Service with `publishNotReadyAddresses`, an API Service selecting every voter, a PDB
  `minAvailable: 2`, preferred anti-affinity/topology spread and a NetworkPolicy. Only ordinal 0
  calls `--init`; the other voters receive the initial membership from the leader. Added the
  leader-aware `LedgerClient` and API-address redirect: the API server maps the leader's Raft host
  to the cell's uniform API port, and the client re-dials and caches the leader for writes and
  reads. Tests: mock follower → leader redirect and cache (1), plus the existing 3-voter cluster
  suite. Live OrbStack: seed through the multi-voter Service; deleted the leader pod, which
  recreated on its PVC and all three voters became Ready; a direct follower deposit redirected to
  the leader and replicated to all three (`BTC 10 -> 16`, `seq 6 -> 8`); PDB allowed one voluntary
  disruption. The lab NetworkPolicy allows the OrbStack `192.168.194.0/24` node/pod CIDR for
  kubelet probes and same-node traffic; production must replace it. The single-voter `ledger`
  cell was still the order-system integration target at that point; it has since been removed in
  favor of `ledger-ha`. Remaining #39: 5-voter profile, read
  policy/`min_seq`, membership/bootstrap RPCs, `TransferLeader`, transport metrics/health and
  quorum-loss/log-reversion evidence.

- **2026-12-02 — Ledger Raft streaming transport and role-specific channels (#39).**
  Added bidirectional `AppendStream` to the ledger Raft proto/client/server
  (`RaftNetworkV2::stream_append` + `Raft::stream_append`) with an in-flight counter so an idle
  heartbeat does not time out. Added role-specific replication/heartbeat/snapshot channels and
  profiles, server HTTP/2 stream/connection windows and keepalive, 64 MiB message limits,
  `RPCOption`-driven snapshot chunk sizing (8 MiB cap), and a 5 s bounded gRPC drain followed by
  abort so a long-lived stream cannot hold shutdown. The 3-voter test config moved to production
  500/1500 timings; leader-kill, place/fill/cancel and learner snapshot-install tests pass.
  Ledger 27 lib + 3 cluster + 1 ingest + 1 dispatch + 5 single-node tests pass; fmt/clippy clean.
  Remaining #39: read policy/`min_seq`, membership/bootstrap RPCs, `TransferLeader`, transport
  metrics/health, quorum-loss/log-reversion evidence and the 3/5-voter StatefulSet.

- **2026-12-02 — Terminal ledger wallet with Binance `Avbl`/`Max` (#37).**
  Added `GET /demo/api/assets?target=&user_id=` to the order BFF. It reads the ledger
  `GetAccount` for the target's base/quote assets and returns Binance-shaped balances
  (`{ asset, free, locked }`, with `free` = ledger available and `locked` = held) as exact
  `Fixed` decimal strings. A target without `ledgerAddr` reads the selected pair's base/quote
  through the first ledger-enabled target's client and merges in that target's pair, so the wallet
  can show GBP/USD and BTC/USDT together; `enforced` stays false for that symbol.
  The trading terminal polls it with the 1 s desk state and renders a Wallet panel
  (Total/Free/Locked) plus the ticket `Avbl` line for the spend asset (quote on a buy, base on a
  sell) and a `Max` button that floors to `base_lot` for base-volume orders or the quote precision
  for quote-volume orders. Also fixed the post-write state refresh to pass `user_id`, so a write no
  longer briefly replaces the per-user view with the all-user snapshot. Live-verified on OrbStack
  with user 1 on BTC/USDT (`9 BTC`, `1,050,005 USDT`): a `Max` buy of `20.998 BTC` at `50,005`
  froze `1,050,004.99 USDT`, the wallet showed it under Locked while free dropped to `0.01`, and the
  cancel released it. The lab ledger was seeded with GBP/USD (`10,000` each for users 0-999), and
  the default GBP/USD screen showed GBP/USD alongside BTC/USDT. Deployed as
  `matchengine-order-system:arm64-v13` and `matchengine-trading-terminal:arm64-v8`; screenshots
  `docs/trading-terminal-wallet.png` and `docs/trading-terminal-wallet-gbpusd.png`.
  Order-system 54 and ledger 37 tests pass, with fmt/clippy clean.

- **2026-12-02 — OrbStack #37 integration test, gRPC-only fixes and ledger lab cell.**
  Deployed the enforcement stack to OrbStack: engine shards `fx-eu-01`, `fx-sup-01` and
  `me-btcusdt` on `matchengine-raft:k8s-nats-arm64-v8` (`fx-eu-02` remains Reserved), ledger
  `matchengine-ledger:arm64-v3`, order BFF `matchengine-order-system:arm64-v9`, manager/operator
  `operator-v110`. The operator reconciled the dedicated `me-btcusdt-leader` Service with the gRPC
  port (`21001` + `22001`) and the shard NetworkPolicy admitting `match-ledger` on `22001`. The
  ledger was seeded with 1,000 users × 10 BTC / 1,000,000 USDT (2,000 deposits, idempotent on
  re-run), the ingestor bootstrapped at the engine tail `8820:0` and the `btcusdt` target ran with
  `ledgerTarget: 11`. Live evidence: a 1 BTC buy at 50,005 froze exactly 50,005 USDT; a crossing
  sell at 50,000 filled at 50,005 and moved user 0 to 11 BTC / 949,995 USDT and user 1 to 9 BTC /
  1,050,005 USDT with the hold released; a 0.5 BTC cancel released its hold; the cursor advanced
  `8822 → 8823 → 8825`. After the ledger v3 restart the cursor and balances were unchanged and the
  ingestor restored `8825:0` (no tail jump); a second 0.1 BTC round-trip settled 5,000.5 and moved
  the cursor to `8827:0`, matching the engine tail. Two defects were found and fixed: the order
  BFF gRPC client used tonic's 4 MiB decode default, so the 4.8 MB eurusd full-book read failed
  (`order_system/src/engine_grpc.rs` and the ledger clients now use 64 MiB); and
  `ingestor --start-at-tail` called the engine's HTTP `/events/status` even though the shard
  policy only admits the gRPC port, so `GrpcEventSource::tail` now uses
  `MatchEngineApi.EventsStatus` for the default transport. The BFF made zero HTTP `/write` or
  `/events` calls; the only engine HTTP event log was the operator's own tail probe. Verification:
  engine `fmt` and 358 tests, order-system 54, ledger 37, control-plane 247 lib plus integration
  tests, and all four fmt checks pass. Lab caveats: the ledger is a single voter outside the
  renderer, `fx-eu-02` is Reserved so `audusd`/`usdjpy` return `503`, the live 202-timeout and
  `Σ user + clearing = 0` probes were not forced (unit/cluster coverage only), and the ingestor's
  leader Service channel follows pod restarts but can pin a demoted leader until the connection
  resets. No commit or push.

- **2026-12-02 — Ledger scale-out investigation: user-range cells, not asset/symbol shards.**
  Clarified `docs/spot/IN_MEMORY_ASSET_MANAGEMENT.md` §5.4.1/§6.2/§11.5 and
  `docs/spot/LEDGER_RAFT_IMPLEMENTATION.md`: the v1 ledger stays one Raft cell; the scale-out key is a
  contiguous user range (D7), with pre-trade holds, per-cell clearing accounts and projector
  reconciliation. Per-asset sharding is for custody/treasury, per-symbol for derivative
  positions/margin, not for spot balances. Open: a `SettleBatch` throughput benchmark, a stored
  user→cell mapping, and a durable match-event bus before running many cells.

- **2026-12-02 — Order-system and clearing enforcement integration, gRPC internal APIs (#37, partial).**
  Added the trusted-service `MatchEngineApi` on the engine gRPC listener (`Write`, `Read`, `Events`,
  `EventsStatus`, `NodeStatus`) with the same edge validation, symbol guard, intake timestamp and
  admission limit as the JSON routes. The order desk now uses a leader-aware gRPC engine client and,
  when a target has `ledgerAddr`/`--ledger-addr`, reserves spot funds with `PlaceIntent`, binds the
  engine sequence and leaves ordered event application to the ledger ingestor; a rejected amend
  releases its delta, while a cancel stays pending until a terminal event. The `dispatcher` binary
  drains committed intents after a BFF crash. `MATCHENGINE_HTTP_WRITES=0`
  refuses order mutations on JSON `/write`/`/write_batch` while keeping `ConfigureSymbol`; the ledger
  `ingestor` remains the stateless clearing worker over gRPC `StreamEvents` and `LedgerApi`. The
  intent now carries the complete engine order (`wire`/snapshot v4). Tests: engine gRPC service (2), order-system gRPC client
  (1), order-system ledger intent flow (1), dispatcher recovery e2e (1) and the full
  engine/order/ledger suites. The `202` unknown-outcome response and
  `GET /demo/api/orders/{intent_id}` status polling are implemented; the ledger parks a fill that
  races a pending amend (`fill_during_pending_amend_is_parked`), and
  `three_voters_accept_place_fill_and_cancel_across_failover` proves the intent lifecycle spans a
  leader kill. Remaining: dispatcher claim/lease, per-target clearing leases/HPA and network identity
  enforcement.

- **2026-12-02 — Ledger fill ingestion, settlement and clearing (#36).**
  Added `ApplyEngineEvents` and `SettleBatch`; a replicated `(target, engine_id)` cursor, a
  `(target, engine_sequence)` order index, and settlement-id dedupe. `SettleBatch` stages a clone so
  all fills post or none do. The ingestor reads gRPC `StreamEvents` (postcard pages) or JSON
  `/events`, validates exact notional/fees, converts to compact `EngineEvent`s and submits one
  atomic page command. Unknown fill sequences, `notional_overflow`/fee overflows and an expired cursor
  stop the page without advancing the cursor; the worker logs and retries. CL1 runs in the ledger
  process (`--engine-addr`, `--engine-id`, `--target`), and the standalone `ingestor` binary covers
  CL2/clearing-side submission; `GetOrderBySequence`/`GetCursor` expose the state. Wire/snapshot
  version 3. Tests: 27 unit (ingestion/batch/cursor/lifecycle), 5 single-node/API, 1 real-engine→gRPC
  `StreamEvents`→ledger e2e, 2 cluster. Not implemented: a separate clearing policy service, a
  dead-letter/quarantine store (current behavior is blocking retry), dispatcher and PostgreSQL
  projector.

- **2026-12-01 — Ledger order intents, holds and lifecycle (#35).**
  Added atomic `PlaceIntent` (reserve + `OrderIntent` + submit outbox in one Raft entry), scoped
  `(user, target, client_key)` idempotency, `CancelIntent`/`AmendIntent` with delta reserve and
  `ConfirmAmend`/`RejectAmend`, `BindOrder`/`RejectOrder`/`CancelOrder`/`ExpireOrder`, and
  `SettleFill` for both maker and taker with fee/rebate postings, partial fills, price-improvement
  release and `(engine_id, log_index, ordinal)` dedupe with a payload hash. Added `GetOrder` and
  `PendingOutbox` gRPC queries; wire/snapshot versions move to 2 because the command enum and
  canonical snapshot changed. Tests: 10 state/lifecycle tests including a 500-step randomized
  invariant run, 4 single-node/API tests including a fill + snapshot restart, and the existing
  three-voter cluster test. Not yet wired: engine event ingestion, dispatcher, PostgreSQL projector
  and an asset registry.

- **2026-12-01 — Ledger service foundation: Raft, gRPC, snapshots and binary (#35–#41 opened).**
  Added the standalone `ledger/` crate and design/implementation docs. The implemented slice includes
  OpenRaft 0.10 `LedgerTypeConfig`, fixed-width `Copy` commands/responses, a double-entry
  `LedgerState` with deposits, withdrawals, reserves, releases and transfers, `FxHashMap` apply and
  canonical snapshots, direct reuse of `matchengine_raft::store::LogStore`, persistent state-machine
  snapshots, gRPC `Submit`/`GetAccount`, unary Raft AppendEntries/Vote/PreVote, chunked
  `InstallSnapshot`, a 3-voter leader-kill test, a forced-snapshot late-learner test and a node
  binary. The postcard wire benchmark is 33 B / 17.2 ns encode / 16.5 ns decode versus JSON 98 B /
  110.6 ns / 243.2 ns. Tests: 2 unit + 3 single-node/API + 2 cluster; fmt/clippy pass. Not yet wired:
  intents/outbox, engine/clearing ingestion, dispatcher, PostgreSQL projector/reconciler,
  control-plane rendering, authorization and batched/streaming RPC. Commit `f93f461`.

- **2026-12-01 — Production history schema, HA and network contract (#6).**
  `--tdengine-auto-create=false` now runs a read-only verification path instead of DDL: database
  precision/KEEP/replica/vgroups/cache, required columns/tags on every stable and symbol child table,
  and `bar_meta.schema_version`. `MarketDataHistory` gained `replica`, `vgroups`, `keepDays`,
  `autoCreate`, `leaseApiCidr` and `leaseApiPorts`; the renderer emits the TDengine flags and adds
  `matching.io/role: market-data` to history pods so the HA NetworkPolicy selects them, and its
  TDengine egress rule matches both the lab `app: tdengine` pods and the HA
  `matching.io/role: market-data-history` StatefulSet. Lease writer egress can be pinned to an API
  CIDR/ports, with the lab fallback retained when unset. UTC `1d`/`3d` rollups now use fixed
  `INTERVAL(24h)`/`INTERVAL(72h)` instead of calendar units, open gap notices are re-appended daily
  so they outlive `KEEP`, and database/symbol identifiers reject leading digits and reserved TDengine
  words. Verified live against TDengine 3.3.6.13: the gated exactness test, a read-only verification
  against the lab `market_bars` schema, `/klines` 24h windows and both TDengine gated tests pass;
  service suite (102 lib + 28 history + 27 WS) and control-plane tests (247 lib + integration) pass,
  as do fmt/clippy. Deployed as `matchengine-marketdata:history-arm64-v24` and
  `matchengine-k8s-control-plane:operator-v108`; all five services reconciled with the new flags and
  role labels. A live writer test with `autoCreate: false`, `vgroups: 1`, `replica: 1`,
  `keepDays: 3650` and a scoped Lease API rule verified the existing schema without DDL, acquired
  its Lease and kept writing exact bars; `/ready` stayed `200`, WS depth updates and Ping/Pong
  worked, and subscription metrics returned to zero. The lab CR was then restored to its permissive
  defaults (`autoCreate: true`, fallback egress) so a future database reinstall still bootstraps.
  Remaining: production CRs must set `replica: 3`, `autoCreate: false` and explicit API
  CIDR/ports; the lab keeps the fallback.

- **2026-12-01 — `history-arm64-v23` deployed to the OrbStack lab for integration testing.**
  All five `MarketDataService` CRs (`fx-eu-01`, `fx-eu-02`, `fx-sup-01`, `me-btcusdt`,
  `global`) now run v23 and report `Ready`/1 replica. The v21 deployment exposed two integration
  defects that the unit suite missed, both fixed before v23:
  `decode_nats_frame` compared the NATS subject number directly with the canonical wire stream, so
  feeds with `stream_base=2011` (nzdusd/eurusd status and depth frames) were rejected as semantic
  mismatches; it now maps `subject = base + (canonical - 2001)`. The per-connection `StreamMap`
  forwarder also dropped its guard before its receivers on abort, leaving zero-receiver registry
  keys; stream drop order and a `try_subscribe` prune now make `streams`/`subscriptions` return to
  zero after close.
  Integration checks: all CRs Ready; nzdusd frames accepted on base 2011; gbpusd and btcusdt
  `/klines`/`/bars` serve exact values with `seq`/`rev`/`f`/`L`; live WS depth, Ping/Pong and
  subscribe/unsubscribe pass; a close returns both registry metrics to zero; `bar_gaps` has
  `i`/`reason`/`detail`. `fx-eu-01` had a pre-existing 7.3 MB stale gbpusd spool that exceeded the
  120 s startup probe and crashlooped; the files were archived under
  `/tmp/market-data-spool/archive-gbpusd-*` (local backup in `/tmp/fx1-spool`) and the pod then
  started and served gbpusd. Full service suite (100 lib + 27 WS + 25 history), fmt and clippy pass.
  The CRs remain on v23; no commit was made.

- **2026-12-01 — WebSocket/API abuse bounds before the 4,096 tier (#4).**
  Connection admission now reserves a slot with a CAS permit before the handshake and records
  accepted/rejected counters. Session writes, pings, pongs and closes are bounded by a configurable
  timeout; a full/byte-heavy outbound queue waits for a slot to enqueue `1013` instead of silently
  leaking the session. All inbound frames count toward the 5/s limiter; client Ping gets Pong and
  binary/continuation frames close with `1003`. The registry enforces a process-wide receiver budget,
  kline subscriptions are limited to configured intervals, and one multiplexed forward task now
  serves every subscription on a connection. The snapshot requester uses a bounded 64-entry queue
  with per-symbol client debounce (startup/recovery requests bypass it). Per-connection and global
  queued-byte budgets cover forwarders, control responses and kline snapshots. `/bars` clamps an
  explicit range to `limit`, gap lookups query only overlapping rows, every TDengine REST response is
  capped at 32 MiB, and history flushes are `batch_rows`-chunked. Tests cover atomic admission, byte
  budgets, all-frame limiting, the global subscription cap, Ping/Pong, binary rejection and snapshot
  coalescing. A 4,096-client exact fan-out run delivered 409,600/409,600 frames (31.4 ms feed,
  194.6 ms drain, zero errors/EOFs/closes). The 4,096 × 1,024 stream combination is intentionally
  rejected by the global receiver cap; broader capacity remains #18. Working tree only; not
  committed.

- **2026-12-01 — Feed semantic identity and critical-task supervision (#5).** Startup now rejects
  duplicate symbol ids, duplicate or mismatched sources and unsafe NATS subject prefixes. Every
  decoded frame is checked before dedupe/apply: a frame for another configured symbol is ignored as
  shared-transport traffic, while an unconfigured `symbol_id` or a stream/body mismatch increments
  a metric, marks the symbol's `semantic_error` and makes `/ready` fail until restart. Feed tasks,
  the history writer/spool/REST tail and the HTTP task register drop guards; a task that exits or
  panics while the service is running makes `/health` return `503`, `/ready` include the failed
  task, and the binary exit so Kubernetes restarts the pod. `/ready` now exposes task health and
  per-symbol semantic state. Tests cover unconfigured/foreign ids, stream/body mismatch, feed-task
  exit, panic supervision, duplicate/mismatched startup and NATS prefix validation. Full service
  suite (95 lib + 24 WS + 25 history), fmt and clippy pass. Working tree only; not committed.

- **2026-12-01 — Historical provenance, repair and query contract (#16) completed.** Rollups keep
  row-coherent first/last trade pairs; the writer publishes a persisted repair floor and
  `/bars?since=` returns `410`/`X-Bar-Oldest-Seq` below it. `bar_gaps` now carries interval, reason
  and detail (idempotent `ALTER STABLE` upgrade; legacy rows decode as feed-wide), so a 1s hole no
  longer blocks a 1m/5m read, while feed-wide losses still block every interval. Native `/bars`
  fails closed with `409` and `X-Bar-Open-Gaps`; `/klines` deliberately keeps the Binance-shaped
  dense array and exposes the same overlap in that header. Live and replayed kline frames carry
  additive `k.seq` (engine `market_seq`) and `k.rev` (history revision). Regression coverage adds
  interval-scoped gap reads, Binance `/klines` header behavior, live payload provenance, the
  legacy-gap read fallback and a real TDengine 3.3.6.13 gap-schema migration test. Full service
  suite (90 lib + 25 history + 19 WS) and fmt/clippy pass; image rollout remains part of #2.
  Working tree only; not committed.

- **2026-12-01 — History writer fence and exact recovery (#3) implemented.** `bar_state` gained a
  monotonic `fence BIGINT` (existing stables are upgraded with `ALTER STABLE`), startup allocates
  `max(fence)+1`, and every bar upsert runs `upsert_fenced` with a pre/post durable-fence check. A
  stale writer gets `PermissionDenied`, clears pending/blocked work through `fence_out`, holds
  finality non-authoritative and requires a restart. Writable history is rendered as one replica
  with `strategy: Recreate` and an HPA capped at one. The REST tail returns
  `BackfillOutcome { written, complete, resume_from_us }`, follows Binance `/api/v3/klines`
  inclusive-`endTime`/short-page pagination, and tracks a cursor per `(symbol, interval)` so a page
  cap resumes at the first unprocessed window. REST and live writes share a per-symbol merge lock
  across the existing-row read and upsert; spool replay streams day files and repairs a complete
  unterminated record or truncates a torn tail; audit/gap/revision rows use a strictly increasing
  process-wide microsecond allocator. Regressions: `page_cap_reports_the_first_unprocessed_window`,
  `rest_waits_for_the_symbol_merge_lock_before_touching_the_store`,
  `spool_repairs_a_torn_tail_on_open`, `spool_replay_ignores_a_torn_tail_without_startup_repair`,
  `spool_repair_keeps_a_complete_unterminated_record`, `audit_timestamps_are_strictly_increasing`,
  `stale_writer_fence_is_rejected`, `stale_writer_fence_is_rejected_before_the_insert` and
  `fencing_clears_pending_and_holds_finality`. Service 85 lib + 3 main + 1 archive + 19 history +
  19 WS tests pass; k8s-control-plane 247 tests, fmt and clippy pass. Live validation on OrbStack
  (`matchengine-marketdata:history-arm64-v18`, `me-btcusdt-marketdata`): `ensure_schema` added
  `bar_state.fence`; the writer started at fence 1 and reported authoritative finality; inserting a
  higher fence 99 made the next upsert log `history writer fenced; restart required` and
  `/history/status` immediately held finality (`input_incomplete=true`); a pod restart read fence 99,
  allocated 100, and returned `authoritative_finality=true`. A subsequent fill advanced the durable
  cursor from 8814 to 8816 and served its kline. That first pass ran on the older `operator-v105`,
  so `/tmp` was an emptyDir and the intermediate fill at log 8815 could not be replayed. The operator
  was then rolled to `operator-v106`, the `TradingTerminal` CRD was applied, and the matching RBAC
  (including PVC create/update) was applied: all four writable services were rolled to
  `history-arm64-v18` and now run one `Recreate` replica with HPA max 1 and bound 1 Gi
  `ReadWriteOnce` history-spool PVCs; `global` stays read-only. On btcusdt, the writer created
  `/tmp/market-data-spool/btcusdt/<writer>.trades` on the PVC; deleting the pod immediately after a
  fill replayed it from the spool, stored the bar and advanced the durable cursor to 8818 with
  `authoritative_finality=true`. Fence, PVC and spool replay are live-validated; a true two-writer
  split-brain drill remains. Working tree only; not committed.

- **2026-12-01 — Queue re-prioritized for OrbStack-lab validation.** Stable IDs retained; added
  `Rank`, `Class` and `Lab` columns and reordered the active queue around lab-validatable
  functional/data-integrity defects, then WebSocket performance/DoS and security depth, then
  rollout/evidence. #1 stays rank 1 as the only P0 security gate. #16 was promoted to P1 and
  #31/#33 to P2; #8 is now lab-ready for a 3-pod NATS test instead of blocked. Blocked
  production gates (#9/#10), deferred gateway (#12) and docs/optional work moved below the
  lab-validatable items. #22 left the active table (done; details above). The new "First OrbStack
  passes" section records the concrete validation route for the top items. No code changes;
  working tree only; not committed.

- **2026-12-01 — Engine feed completeness (#22, U9 residual) implemented.** `BarAgg` now seeds
  `last_live_ms=0`, so the first fill of a window publishes a live BAR immediately and a
  single-fill window no longer waits for a later fill; the 1 Hz live-bar gate is unchanged and
  the feed still has no timer. `StateMachineStore` now emits one tap frame for every mutating
  market request, including parked stops and no-op purges that produce no event and no depth
  journal entry, and the processor always publishes exactly one `DEPTH_DELTA` per frame (empty
  when no visible level changed). `market_data_system`'s `DepthWindow` advances its sequence
  range on an empty delta without marking the window changed, so no empty WS frame is emitted
  and the next `(U, u)` remains contiguous. Regressions: `first_fill_of_a_window_publishes_a_live_bar`,
  `every_frame_publishes_a_depth_delta_even_without_depth_changes`,
  `parked_stop_publishes_an_empty_market_frame`,
  `empty_depth_updates_keep_the_range_without_a_frame` and
  `empty_depth_messages_advance_contiguity_without_a_frame`; the wire round-trip and byte
  assertions now cover an empty `DepthDelta`. Engine 239 lib + 106 cluster tests,
  service 75 lib + 3 main + 1 archive + 19 history + 19 WS tests, fmt and clippy pass. No wire
  bump; bar `q` remains #34. Working tree only; not committed.

- **2026-12-01 — `MARKET_DATA_PLAN` reviewed against code; residuals queued, no code changes.**
  Confirmed done: U8 deterministic keys/wire v7, U10 lazy Aeron publications with periodic snapshot
  and heartbeat, U11–U13 service assembly/WS/protocol, U14 health/metrics/shutdown, U15
  engine→service→WS test and `ws_fanout` numbers. Found: `DepthDelta` is emitted only when visible
  depth changes, so event-only entries are absent from the depth stream (the service derives `U`/`u`
  itself); `BarRecord` has no `quote_volume` and the wire is already v7, so adding `q` would be a v8
  break; `BarAgg::new` seeds `last_live_ms` with the trade time and suppresses the first live BAR;
  Aeron publications never close on leadership loss; there is no two-instance payload-parity test;
  and the plan's version/status banner is stale. Queued as #22, #23, #33 and #34, with docs in #21
  and the Linux pinned fan-out run in #18. Working tree only; not committed.

- **2026-12-01 — Historical bars deployed and live-validated (OrbStack, TDengine 3.3.6.13).** Rolled
  `matchengine-marketdata:history-arm64-v17` to four writer services and the read-only global in
  `match-eu-1`. Live checks: `sealed_through = event_watermark - 1500 ms`; btcusdt
  `authoritative_finality=true` with its durable cursor on the last applied fill; the global mirrors
  the same cursor and reports `writer=null`; gbpusd held 104,464 legacy durable gaps, stayed
  `input_incomplete=true`/non-final, `/bars` returned `X-Bar-Open-Gaps` plus synthetic windows, and
  its persisted `last_ord=i32::MAX` remained readable; `/klines`/`/bars` matched TDengine's exact
  18-decimal values; `/bars?since=` returned `seq`/`rev` repair rows. Deleting the TDengine pod
  produced an immediate `503` (no silent empty fallback) and the same query recovered with the
  stored bar. Two live-only defects were fixed: TDengine 3.3 reserves `keep` (now backtick-quoted in
  the retention probe, with a regression test) and legacy `bar_state.first_ts` could sit ahead of
  the stored bars, making pre-restart `/klines` ranges look pre-listing (startup now reconciles and
  persists the earliest stored time). `410`, `REPLICA 3`/VGROUP and non-UTC `INTERVAL` remain
  unverified. Working tree only; not committed.

- **2026-12-01** — Historical correctness and event-time finality implemented. Every TDengine
  TIMESTAMP column now uses one strict decoder (exact microseconds or RFC3339 with a timezone) and
  `bar_gaps.open` requires a JSON boolean. The feed publishes a deterministic event-time watermark
  only for trade/depth/bar/status events; idle heartbeats, reset snapshots and GAP frames cannot
  advance it. The builder seals only from that watermark plus the configured lag, `seal_due` reads
  no clock, and `/klines`/`/bars` derive finality from durable `bar_state` with a lagging floor.
  Late-window identity now re-derives every prior fill and compares all aggregate/provenance fields,
  and every independent blocked window stays protected. Rollup selection uses tri-state range
  probes and returns `503` on query failure; verified KEEP returns `410` for wholly expired ranges
  while pre-listing ranges stay empty; typed DECIMAL/TIMESTAMP/INT validation quarantines a poison
  row and persists valid siblings. `/history/status` and `/ready` expose watermark, lag, blocked
  windows and `authoritative_finality`. A verifier pass then closed four follow-ups: trade-log
  adjacency no longer fabricates gaps (non-trade Raft entries are normal), plain writer lag no
  longer writes durable gaps, only exact sealed-window rewrites close repairable local gaps while
  input-loss ranges stay open, `/history/status` reads durable open gaps even on read-only
  replicas, a benign `Reconnected` signal no longer poisons finality, and tap drops are attributed
  per symbol. Follow-up hardening gives every independent source loss its own durable range, bounds
  the `bar_last_ord` cursor to TDengine `INT` so a blocked `(1,0)` window cannot corrupt
  `bar_state`, and queues a failed REST gap close for retry on the next poll (MDS-I08, partial).
  Market-data 74 lib + 19 history + 18 WebSocket tests, fmt and clippy pass. Working
  tree only; not committed. Live TDengine 3.3.6.13 validation is recorded in the deployment entry
  above.

- **2026-11-30** — Market-data audit blockers remediated. `docs/MARKET_DATA_SYSTEM_AUDIT_2026-11-30.md`
  now keeps MDS-B01–B04, MDS-I18 and MDS-SQL05 in its remediated-history section rather than the
  active findings. The fixes reject zero/unsupported historical intervals, force boundary-checked
  resync after source loss, re-derive late history windows from exact retained fills, and prevent
  durable cursors advancing beyond successful per-interval writes. Writer spools use a bounded 1 Gi
  RWX PVC; operator pruning is scoped to market-data claims so shard PVCs are untouched. Malformed
  or non-2xx TDengine responses no longer acknowledge writes. Market-data, control-plane and Aeron
  tests, fmt and clippy pass. Committed in `eedf9e1`; live TDengine remains unrun and the changes are
  not deployed.

Completed work is summarised here; detailed evidence, measurements and implementation notes remain
in git history and the linked docs. For the full history, check out `TODO.md` from an earlier commit
(`git log -- TODO.md`).

- **2026-11-28** — Production-overlay terminal patch cleanup (`717f1f8`): removed the stale
  `match-terminal` Deployment image patch after the `TradingTerminal` CRD took over rendering.
  The terminal digest now belongs in `TradingTerminal.spec.image`; all three Kustomize builds pass.
- **2026-11-28** — Quorum-loss test flake fixed: the write that verifies recovery was pinned to the
  first elected survivor, which could step down before the write landed and return `NoLeader`. It
  now goes through a member-aware client across nodes 2 and 3. Six full-suite runs (two default, four
  with `MATCHENGINE_TEST_TIMEOUT_SCALE=2`) pass with 106 cluster tests.
- **2026-11-28** — Interrupted-membership test flake fixed: after killing the leader it pinned the
  first agreeing survivor for `add_learner` and the follow-up write, which could step down before
  those calls and return `NoLeader`. Both now go through a member-aware client. Five full-suite runs
  (three default, two with `MATCHENGINE_TEST_TIMEOUT_SCALE=2`) pass with 106 cluster tests.
- **2026-11-28** — `test_partition::restarted_former_leader_with_stale_log_cannot_disrupt_quorum`
  flaked on CI with `NoLeader`: after killing the leader it pinned the first agreeing survivor id,
  which stepped down before the next write burst. The test now waits for a *stable* leader (two
  agreeing samples 500 ms apart), performs post-failover writes through a member-aware client that
  follows the current leader, and re-confirms the leader before capturing the term used by the
  PreVote proof. All final writes also use the member-aware client. Three consecutive CI-setting
  full-suite runs pass (106 cluster tests).
- **2026-11-28** — CI cluster-test flakes fixed. GitHub runners are ~2.5x slower than a dev laptop;
  short fixed deadlines failed on five tests (including the supervisor's `children did not start`).
  Cluster wait deadlines now go through `common::wait_secs`, scaled only in CI by
  `MATCHENGINE_TEST_TIMEOUT_SCALE=2`; sleeps and Raft election/heartbeat timeouts stay fixed. The
  two process-wide test hooks without a target filter (`MATCHENGINE_TEST_LEASE_SKEW_MS` and the
  reversion watcher overrides) gained `_TARGET` HTTP-address filters so parallel tests cannot
  affect each other. The fsync-failure test no longer requires observing a transient 503 (a fast
  recovery legitimately goes straight to ready). Local runs pass with CI settings and with the
  `async-wal` feature; fmt and clippy clean.
- **2026-11-27** — P2 Raft edge cases E13–E20 from `docs/RAFT_EDGE_CASE_TEST_MATRIX.md` implemented,
  closing all 20 cases. `test_quorum.rs` covers five voters losing quorum and a whole-cluster
  no-fsync restart with different tails; `test_determinism.rs` compares identical event tapes across
  failover, snapshot/truncation and a Day close during transfer; `test_transport.rs` injects tonic
  statuses into unary and stream append; `test_client.rs`, `test_membership.rs` and `test_async_wal.rs`
  cover exhausted discovery, read auto-forward, concurrent learners and pending-tail loss. Engine
  suite: 236 lib + 106 cluster tests, plus 3 async-WAL tests, fmt and clippy pass.
- **2026-11-27** — Trading terminal CRD integration (#17) shipped. `TradingTerminal` is the eighth
  `matching.io/v1` CRD, with model/catalog/CRD plumbing, a renderer emitting the nginx Deployment,
  Service, Ingress, PDB, HPA and both NetworkPolicies (inline `DNS_UPSTREAM` resolver, pinned md/desk
  upstreams, `maxUnavailable:0`), operator observe/status/prune wiring, backup/reconcile/CLI support,
  manager create/list/detail/manifests/upgrade endpoints with an image picker, validation, and a
  fourth manager view linking to the WebUI. The browser still reaches order entry only through the
  order-system BFF and market data only through the market-data service — never engine `/write`.
  `deploy/terminal.yaml` is now a legacy fallback and the production overlay no longer includes it.
  Control-plane suite: 245 lib + 7 bin + 8 integration tests, fmt and clippy pass.
- **2026-11-27** — P1 Raft edge cases E06–E12 from `docs/RAFT_EDGE_CASE_TEST_MATRIX.md` implemented.
  `test_min_voters.rs` rejects a live shrink below four voters while writes keep committing;
  `test_leadership.rs` transfers leadership through both the console action and `Raft::trigger()`
  under continuous write-batch load; `test_read_policy.rs` drives the real `ReadIndex` fallback from
  `local_lease` with a debug clock-skew hook; `test_snapshot.rs` covers a follower's pre-install event
  cursor contract and snapshot-stream cancellation with retry; `test_concurrent.rs` proves 800 keyed
  writes across a leader kill produce contiguous unique sequences with no duplicates and identical
  tapes; `test_failure.rs` injects an fsync failure at the commit marker and verifies no false ack
  plus a `/ready` gate until recovery. All hooks are debug-only/inert by default. Engine suite: 236
  lib + 98 cluster tests, fmt and clippy pass. E13–E20 were completed the same day (see above).

- **2026-11-26** — Stop and GTD index refactor (#21) shipped. Parked stops moved from a scanned
  `Vec` to a sequence-keyed `BTreeMap` with a trigger-ordered index and an elected set; election
  keeps admission order via the sequence-ordered elected set, `observe_trade` walks only trailing
  stops, and cancel/amend lookup is by sequence. GTD/Day deadlines moved to expiry-keyed maps
  (`match_engine/src/order_book/indexes.rs`), so purges split off only due entries and no longer
  rescan bids, asks and stops; the legacy purge output order is preserved by sorting the due set.
  Derived indexes are `#[serde(skip)]` and rebuilt after snapshot install; `StateMachineData` and
  snapshot v11 are unchanged. Added five conformance cases (cascade election order, deadline
  advancement past cancelled/parked orders, Day/GTD purge ordering, expiry bookkeeping across
  fills/amends, multi-stop trailing updates) plus a test-only index consistency assertion after
  every randomized operation. Full engine `cargo test`, Clippy and fmt pass. A paired `replay_mix`
  A/B measured ~5x (170 ms → 33.6 ms warm p50); remaining order-book opportunities are in
  `docs/ORDER_BOOK_PERFORMANCE_REVIEW.md`, with measurements in `docs/PERFORMANCE.md`.
- **2026-11-26** — Order-book review findings implemented (measurements in `docs/PERFORMANCE.md`;
  `SymbolConfig` is borrowed instead of cloned on every apply (rest 3.17 → 1.17 allocs/entry and the
  `apply_path --check` ceilings were tightened); `PegIndex` replaces the full-ladder peg discovery
  scan (zero-peg apply 19 µs → ~0.5 µs, 32-peg apply ~16 µs → 4.3 µs) and `peg_target` computes only
  the BBO each peg needs; `observe_trade` reuses a trailing-stop sequence buffer (3.00 → 2.00
  allocs/entry); `depth`/FOK preflight no longer box their iterators. Two informational harness modes
  (`apply_path --peg`, `--trail`) and a peg-index conformance test were added. Full engine tests,
  Clippy, fmt and all three CI bench gates pass. F4b depth aggregates and F6–F8 remain open.
- **2026-11-26** — Apply-path review findings implemented (measurements in `docs/PERFORMANCE.md`;
  Responses are built only when openraft supplies a responder (follower/replay entries now pay no
  sequence string or event copy), batch events are published with one sink call and incremental
  growth, and the market-data frame's event copy happens after the state-machine lock is released.
  `apply_path` rest/cancel/fill/batch-rest allocations fell from 1.17/1.00/2.00/1.19 to
  0.17/0.00/1.00/0.21 per entry and the ceilings were tightened; batch-rest bytes fell from 1,875 to
  1,141 per entry. New `--sink` and `--tap` modes close the sink/tap measurement gaps, and
  `batch_publishes_one_market_frame_per_sub_request` plus
  `configured_symbol_id_mirror_follows_apply_and_restore` pin the frame and symbol-mirror semantics.
  The HTTP leader symbol guard also reads a lock-free mirror instead of taking the state-machine
  lock. Full engine tests and all three CI bench gates pass.
- **2026-11-26** — Apply-path follow-ups: idempotency keys are shared as `Arc<str>` with
  `Arc<SubmissionRecord>` in both dedupe collections (`apply_path --ids` 3.32 → 2.32 allocs/entry),
  and snapshot `to_content()` reserves the order vector once instead of building two temporary
  Vecs. New `apply_path --ids` and `--batch-peg` modes close two more measurement gaps: a
  128-request batch over 32 pegged orders costs 2.21 µs/entry against 0.22 µs/entry without pegs.
  A4 stays open — removing the per-sub-request peg pass changes which response owns the peg events.
- **2026-11-26** — OrbStack validation of the index/apply-path changes. Docker Hub was unreachable
  from the development host, so the engine was cross-compiled for `aarch64-unknown-linux-musl` with
  `cargo zigbuild` and the static binaries were layered onto the cached runtime image
  (`matchengine-raft@sha256:eb561d18…`). The manager upgrade API rolled all four shards
  (`fx-sup-01`, `fx-eu-01`, `fx-eu-02`, `me-btcusdt`) one at a time; every shard returned to Ready
  with 4/4 updated pods and zero restarts. A live smoke test on `fx-sup-01` verified idempotent
  `Place` retry, a 2-request `/write_batch` with continuous ordinals, `/read`, `/events`,
  `/admission/status` and a gap-free market-data feed; terminal and manager still return 200.
  Inside an OrbStack Linux container the cross-compiled test binaries passed 230 lib + 84 cluster
  tests, `replay_mix --check` and `book_replay --check`. `apply_path --check` passes on Linux and
  macOS. A cold-process blank-row allocation flake on Linux CI (1 call / 15 bytes) is now covered
  by a second uncounted warm-up and a fixed 4-call/128-byte harness allowance; the engine rows keep
  their tight ceilings.
- **2026-11-26** — Safe retries for Cancel/Amend and typed leader redirect (#7). `client_request_id`
  on `Cancel` and `Amend` shares the replicated 262,144-record dedupe namespace with
  `Place.client_order_id`, so a retry returns the original sequence and events without a second
  mutation. Follower `/write` and `/write_batch` now return `503` with a typed JSON body carrying
  `leader_id`, `leader_addr` and the forward reason; `MatchEngineClient` follows it through
  `/metrics` discovery, preserving the `NoLeader` contract before initialization. Edge validation
  bounds all three key fields and rejects duplicate keys across a batch. New unit and cluster
  tests cover the keys and the raw follower redirect.
- **2026-11-26** — OrbStack rollout of the request-key/typed-redirect engine and the order desk.
  Engine `matchengine-raft@sha256:b67b54a3…` and order-system `matchengine-order-system:arm64-v7`
  are live; all four shards and the desk are Ready. The roll briefly stalled because the driver
  shell exited mid-loop, rolling several shards at once: one replica per affected Raft group kept a
  WAL behind the leader's commit while the leader's stale replication match index prevented log
  re-replication, so `/ready` (and therefore the operator's one-pod-at-a-time gate) stayed false.
  Recovery used OpenRaft's own snapshot path only: trigger a snapshot on the lagging group's leader
  and the intended next leader, purge both logs to that index, then transfer leadership — the new
  leader's empty progress selects snapshot replication and the lagging node installs it over gRPC.
  No custom snapshot pull was added. Live checks: follower `/write` returns 503 with
  `leader_addr`; a Cancel retried with `client_request_id` returns the same sequence and events.
  Terminal, desk and market-data feed remain healthy with zero gaps.
- **2026-11-26** — Leader-side automatic recovery for a reverted follower log. `src/log_reversion.rs`
  samples each peer's `/console/api/node` log tail every 5 s on the leader; two consecutive samples
  below the leader's replication match index call OpenRaft's one-shot
  `Raft::trigger().allow_next_revert(peer, true)` and a probe heartbeat. OpenRaft then resets that
  peer's progress and repairs it with normal append/snapshot replication — no custom pull endpoint,
  no manual install and no membership change. Opt out with `MATCHENGINE_AUTO_RECOVER_REVERSION=0`.
  Unit tests cover the detection predicate; full engine tests, fmt and clippy pass. Live pod deletion
  and forced restarts on `fx-sup-01` recovered through the normal path without triggering a reset.
- **2026-11-26** — Race hardening for the leader-side reversion watcher. The first version sampled the leader's `matched` before probing peers and compared it to a peer's later view, which is subject to cross-node read skew. It now probes first and re-reads matched, leadership and membership from a single fresh metrics read after the round-trip, re-checks leadership just before the one-shot trigger, and requires two *identical* consecutive observations so a catching-up follower is never treated as reverted. `matched` only moves forward, so a stale leader read is conservative; the action itself is a speculative one-shot hint that OpenRaft consumes only on a real conflict, so a false arm is a no-op and cannot lose data. Four unit tests cover detection and the repeat-count rule; full engine suite, fmt and clippy pass.
- **2026-11-26** — Lab TDengine moved from `emptyDir` to an 8 Gi `local-path` PVC in
  `k8s_control_plane/deploy/tdengine.yaml`. Host disk reached 99%, the node raised DiskPressure and
  evicted the TDengine pod 192 times in 35 s; because its data was on `emptyDir`, every eviction
  wiped `market_bars`, and the already-running market-data services kept logging "Database not
  exist" / "Table does not exist". Recovered by pruning 3.4 GiB of Docker build cache, deleting the
  evicted pods, and restarting each writer so `ensure_schema` recreated the database, 7 super tables
  and 57 per-symbol child tables. The PVC change was verified by deleting the TDengine pod again:
  `bars_1s` stayed at 38 -> 57 (grew, did not reset) and no service logged a missing-table error.
- **2026-11-27** — P0 Raft edge cases from `docs/RAFT_EDGE_CASE_TEST_MATRIX.md` implemented.
  `test_quorum.rs` proves a 3→1 cluster rejects writes and recovers without divergence;
  `test_partition.rs` proves a restarted former leader with a stale log cannot disrupt the healthy
  quorum (PreVote-on-rejoin); `test_log_reversion.rs` drives the `log_reversion::spawn()` watcher end
  to end using test-only env overrides (5 s / 2 samples by default, 50 ms / 1 in the test) and
  verifies only the lagging peer is reset; `test_storage.rs` injects a pure middle WAL frame gap;
  `test_membership.rs` interrupts a membership change and requires convergence to one valid voter
  set. Engine suite: 236 lib + 91 cluster tests, fmt and clippy pass.
- **2026-11-27** — Late-join cluster coverage. `tests/cluster/test_late_join.rs` now reads the
  stopped node's WAL segments directly (`read_wal_file`, extracting `WalRecord::Entry.log_id.index`
  rather than the byte offset) and asserts the index lag against the leader's commit. The new
  `late_started_voter_with_persistent_wal_joins_quorum` case keeps the node in the three-voter
  membership while it is down, restarts the same id on its old snapshot/WAL, verifies its live log
  and applied index close the observed lag, and proves it is a voting quorum member by committing a
  further write with a third voter stopped. Full engine suite (236 lib + 86 cluster), fmt and
  clippy pass.
- **2026-11-27** — Market-data manager controls (#9) completed. New endpoints: `PUT
  /api/v1/market-data-services/{name}` (edit, image/release preserved), `POST .../scale` (replicas
  and HPA bounds), `POST .../rollback` (restores the image/release saved by the last update), and
  read-only `GET,POST .../plan` mirroring the shard preview plan. `MarketDataServiceStatus` now
  records `previousImage`/`previousRelease`, written by every image update and preserved by the
  operator's status reconcile; rollback swaps them so the action is reversible. The GUI adds
  create/edit and scale modals, row edit/scale/rollback buttons and a third "preview plan" tab with
  scenario select. Verified with 229 lib + 9 other control-plane tests, clippy/fmt, inline JS syntax
  check and a local file-backed manager smoke test covering create/edit/scale, plan scenarios,
  upgrade→rollback→rollback and invalid-scale rejection.
- **2026-11-26** — Historical bars P1 completed and validated. `--history-lease-prefix` creates one
  Kubernetes Lease per symbol (`<prefix>-<symbol>`) and gates flushes, `bar_state` writes and REST
  backfill per symbol; `--history-rest-tail` backfills missing closed windows from a Binance-compatible
  `/api/v3/klines` endpoint with a 750 weight/min budget, `Retry-After`/`418` handling, `source=rest`
  rows and open/closed `bar_gaps` brackets, while feed-position jumps record gaps that `/bars`
  surfaces as `X-Bar-Open-Gaps`. Added `history/lease.rs`, `history/rest.rs`, CLI and renderer flags
  (`spec.history.leasePrefix`), a service-account/Role for writer pods, metrics and unit coverage.
  Rolled to OrbStack with fast writers on `matchengine-marketdata:aeron-arm64-v14`, global read-only
  querier on `history-arm64-v9` and operator/manager on `matchengine-k8s-control-plane:operator-v104`
  (superseding the earlier `aeron-arm64-v11`/`history-arm64-v8` foundation roll). The rollout fixed
  three deployment bugs: a service-account token only on writer pods, an unqualified API-server
  egress rule because this CNI evaluates NetworkPolicy after service DNAT, and six fractional digits
  in Lease timestamps for Kubernetes `metav1.Time`. Exit criteria exercised live: pausing `fx-eu-02`
  moved `historical-bars-eurchf` to `me-btcusdt` within one renewal tick and the returned writer
  stayed paused; deleting a `1m` bar and pointing a writer at a mock klines endpoint restored it with
  exact values and `source=2` while closing the gap. The mock and test row were removed; all five
  pods are Ready with zero restarts, eight Leases held, `/md/bars` and `/klines` 200.
- **2026-11-25** — Fan-out and slow-consumer soak shipped: `market_data_system/benches/ws_soak.rs`
  and `scripts/market-data-soak.sh` drive local and deployed phases (steady, churn, snapshot storm,
  slow consumers, reconnect) with per-second service/engine metric sampling. Added queue-depth/peak,
  encode CPU, broadcast-lag and close-reason counters to `/metrics`. The deployed run (32 clients ×
  16 streams, 8 symbols) passed all phases: 0 depth gaps, 0 driver errors, `queue_peak` 444 < 1,024,
  no engine tap drops and no restarts. Design in `docs/MARKET_DATA_SOAK_DESIGN.md`, results in
  `docs/PERFORMANCE.md`.
- **2026-11-25** — Review fix pass and OrbStack rollout: all concrete bugs and performance defects
  from `docs/CODE_REVIEW.md` were fixed and the report reduced to two unresolved documentation/security
  items. Highlights: postcard `StreamEvents` pages with an explicit wire mirror, 1 Hz full-book cache
  in the order system with per-user filtering, binary-search event paging, bounded console-proxy body
  and snapshot streams, zero-interval/overflow guards, terminal event/leverage/closed-bar fixes,
  portable `DNS_UPSTREAM`, single-source bridge ConfigMap, bundle/drill pairing, and TDengine debug/
  monitor/INFO log suppression. All six images were rebuilt and rolled on OrbStack; verification
  passed (`VERIFY_OK`): 4 shards / 8 symbols / 5 market-data services, 43 acceptance-render checks,
  observability checks, market feed across 8 symbols and per-user BFF filtering. All Rust and npm
  components were bumped to `0.0.15`. The global market-data service was switched to a read-only
  history querier (`--history-read-only`) and the per-symbol fast services now own the TDengine bar
  writers, removing duplicate upserts from the terminal-facing replica. All remaining review findings are folded into the single list
  in **Top priorities**.
- **2026-11-24** — Manager packaging and image supply (#2 closed): checked in a Kustomize base
  (`k8s_control_plane/deploy/kustomization.yaml`) with CRDs, RBAC, the scheduled backup path,
  ingress and observability, plus `overlays/lab` (single-node TDengine, NATS, terminal, local
  tags) and `overlays/production` (three-dnode `deploy/tdengine-ha.yaml` with per-dnode PVCs,
  REPLICA 3, PDB and NetworkPolicy, restricted Pod Security and digest-pinned images). The manager
  now has a checked-in Deployment/Service/NetworkPolicy with probes, Pod Security and the `http`
  Service port the Ingress expects. `scripts/install-control-plane.sh` applies either overlay and
  wires the templated backup Secrets; `scripts/publish-images.sh` builds all five images with
  version `0.0.14`, writes `docker save` tarballs for the image-GC failure mode, or pushes to a
  registry and renders the production digest patch. CI validates all three builds. Production
  evidence (real registry, object-storage backup cycle, CSI snapshot drill) remains gated.
- **2026-11-24** — Observability and HPA metrics (Top priorities #3 closed):
  `k8s_control_plane/deploy/metrics-server.yaml` registers `metrics.k8s.io` so the five market-data
  HPAs and the one order-system HPA report CPU and scale (verified by driving the order-system
  Deployment to two replicas at a 1% target and back to the floor at 70%). A small Prometheus
  server scrapes the JSON→text bridge for engine/market-data `/metrics`, the operator's per-pod
  reconcile/rollout counters and seven alert rules; Grafana has a provisioned dashboard and
  Promtail ships container logs to single-node Loki. Screenshots live in
  `docs/grafana-observability.png`, `docs/prometheus-targets.png` and `docs/prometheus-alerts.png`;
  install and verification are in `docs/OBSERVABILITY.md` and `scripts/check-observability.sh`.
  Production HA, Secrets and retention remain in the production gates.
- **2026-11-23** — Terminal history, 5m/30m rollups and replay evidence (Top priorities #18 closed):
  the pure-React terminal seeds 500 bars from TDengine `/md/klines` and was deployed as
  `matchengine-trading-terminal:arm64-v4`. `market_data_system` materialises `5m` bars and rolls
  `30m` from `5m` children with a `1m` fallback, checked field-by-field in unit tests and live via
  `scripts/check-30m-rollup.py` (18/18 traded windows). The open `30m` bar's `x` now comes only
  from the event-time watermark. `scripts/replay-continuous.sh` drove a continuous GBPUSD tape
  through the BFF, and the lab seeder gave each symbol its own price scale. The historical-bar P0
  checklist item is closed here; its remaining phases stay in Top priorities #9 (ranked #8 at the
  time of that entry).

- **2026-11-22** — Market-data lifecycle/topology work: `place_symbol` now attaches a new symbol
  to every non-paused `MarketDataService` in its cell (per-symbol NATS group or shard-scoped
  multicast group), with unit tests for both transports. Migration plans carry a
  `wait-for-market-data-feed` step and the operator blocks cutover completion until every
  declaring service reports the symbol ready. NATS 4222 egress is scoped to the NATS pods in both
  engine and service NetworkPolicies, and market-data Deployments spread across hostname/zone.
  The wildcard subscriber bind means no one-per-group-per-node restriction is needed. Live
  validation on OrbStack: `eurchf` (EUR/CHF, id 8) was created through the manager GUI onto
  supervisor shard `fx-sup-01`, all five cell services picked it up, the fast/global feeds
  reported it ready after the one-shot rollout, and
  `ws://fast-ws-fx-sup-01…/ws/eurchf@bookTicker` delivered a real bookTicker frame from the
  seeded book. The test exposed a latent defect — a NATS service declaring plain `symbols` (one
  implicit group) would have had its existing symbols silently dropped by the attachment — fixed
  by expanding the implicit group into per-symbol groups first (`operator-v87`). Remaining
  production gates: multi-node NATS + credentials/NKey + JetStream, and multi-node Aeron validation.
- **2026-11-21** — Added [zzxscodes/pitlane](https://github.com/zzxscodes/pitlane) (`ece9c8a`,
  MIT, single commit) to `docs/THIRD_PARTY_INVESTIGATION.md` as Part VI. Verified against source:
  the `FanRing` fail-closed single-producer/64-reader ring, `ReplicaLog` (a capped in-memory quorum
  match-index log with host-driven leadership — not consensus), and `PreTradeGuard` (ordered
  first-failure-wins rule pipeline with typed codes and fail-closed cover). Three findings entered
  the actionable queue: test/live mode isolation and one-permission-bit-per-route in the P1 security
  workstream, an edge/gateway pre-trade rule pipeline as P2, and a generated-docs diff guard in the
  P2 docs-sync item. No code was copied; no latency claims were reproduced.
- **2026-11-20** — Stateless order system (solution G): removed user-range enforcement from the
  BFF (`--user-id-min/--user-id-max` and `DemoApp::require_user` are gone) and collapsed the four
  order-system shards into one Deployment/Service/PDB/HPA. The renderer emits a base-host Ingress
  (`orders.<ingress>`) plus per-shard alias Ingresses, all targeting that Service; the operator
  reports one observation, the manager API/GUI link to the base host, and the stale static
  `orders-index` redirect was removed from `web-ingress.yaml`. Clients now use one order-desk URL
  with plain Ingress load balancing; the public gateway is deferred (decision matrix and full A/F
  design in `docs/GATEWAY_ROUTING.md`).
- **2026-11-20** — Bounded gRPC drain on shutdown: the live roll exposed engine pods stuck in
  `Terminating` past the 60 s grace period. Instrumentation traced it to `grpc_task.await` —
  tonic's graceful shutdown waits for every HTTP/2 connection to close, and peer `AppendStream`
  replication connections stay open on a live cluster. `MatchEngineNode::stop_background` now caps
  the drain at 5 s and aborts the server task on expiry (safe: the node is leaving the cluster and
  peers retry against the remaining voters). A four-voter roll-under-load regression test failed
  before the fix and passes after; live on OrbStack each pod now terminates in ~6 s and the whole
  roll completes in ~1 minute with every order served.
- **2026-11-20** — Raft-native leader discovery and failover: `MatchEngineClient::with_members`
  re-discovers the current leader from `GET /metrics` on transport failure (the cached leader is a
  hint, not a pin); `TargetSpec.engineMembers` and the control-plane renderer wire the full member
  set into order-system `targets.json`. Validated live on OrbStack: a hard leader kill recovered
  after the election with no client restart, and 1,480/1,480 orders succeeded through a full
  one-pod-at-a-time rolling upgrade. The same live roll exposed the graceful-shutdown defect now
  tracked as P1 #2. Design, alternatives and results are in `docs/LEADER_ENDPOINT_ROUTING.md`.
- **2026-11-19** — Backup view in the control plane: the scheduled jobs publish the verified
  result to the `match-backup-status` ConfigMap, the manager serves
  `GET /api/v1/backup-status?shard={name}`, and the shard page gained a **backup** tab showing the
  newest bundle id/age/checksum, the signed drill kind/age/signer, the configured age limits and
  the exact stale reasons (`not configured` until a record exists). The upgrade gate's
  `lastBackupAt` now uses the real published bundle timestamp in CRD mode. A live run against
  OrbStack exercised the whole path: the daily Job created/verified/drilled/signed a 32-object
  `fx-eu-01` bundle, uploaded it, pruned and published; the hourly status Job re-downloaded,
  re-verified the signature and republished; a synthetic old timestamp produced the `stale` state
  with human-readable reasons. `scripts/backup-local-lab.sh` wires both CronJobs to a shared PVC
  (rclone local path) for labs without object storage, and `deploy/rbac.yaml` gained the two
  namespaced Roles for the publish/read path.
- **2026-11-19** — Scheduled backups and signed drills: `deploy/backup.yaml` adds a daily
  `match-backup` CronJob that creates and verifies a bundle, runs `restore --drill`, signs the
  result, uploads the bundle and drill through `rclone`, prunes objects older than
  `BACKUP_RETENTION`, and fails when the newest bundle or drill is stale. An hourly
  `match-backup-status` CronJob repeats the freshness check from object storage. `restore --drill
  --attest-key/--attest-out` writes an HMAC-SHA256 `<bundle-id>.drill.json` + `.drill.sig`, and the
  new `backup-status` command verifies the signature, shard/namespace, bundle checksums and age
  limits. `deploy/backup-alerts.yaml` covers failed and stale jobs; the control-plane runtime image
  now includes `rclone`. The CronJob script was exercised against the live `fx-eu-01` CRDs with a
  local rclone sink: it created a 32-object CRD-only bundle, drilled and signed it, and
  `backup-status` verified the catalog and signature. The manifest defaults to `BACKUP_MODE:
  crd-only` because the local lab has no CSI snapshot driver; the CSI volume drill remains blocked.
- **2026-11-18** — Order-system image inventory and demo replay:
  `GET /api/v1/images?orderSystem={name}` scopes the picker to the system's repository and merges
  node-cached, running and catalog images; the GUI uses an upgrade modal instead of
  `window.prompt`, and the same current-image selection applies to the market-data picker.
  `scripts/replay-order-system.py` translates the checked-in replay fixtures into demo tickets and
  drives the BFF, user-ID shard routing, leader forwarding and the engine together (`--dry-run`,
  `--keep-book`). README/RUNBOOK examples use the OrbStack ingress hosts and the screenshots were
  refreshed.
- **2026-11-18** — Market-data symbol lifecycle: stopping a `SymbolDeployment` removes it from
  every `MarketDataService` that declares it (rendered args, ConfigMap and per-symbol status);
  starting it re-adds the symbol and rolls the service, and a service with no active symbols scales
  to zero and drops its HPA.
- **2026-11-18** — New-symbol rollout fix and NATS acceptance: adding a symbol to an existing
  containers-mode shard no longer deadlocks the operator. A new Raft group has no leader or ready
  replica until every pod carries its container, so the rollout now treats a zero-ready/no-leader
  deployment as unformed, continues while its new containers are running, and skips its quorum
  gate until it has something to protect. A crash-looping new container still blocks the roll.
  `eurusd-g1` was re-enabled and rolled onto all four `fx-eu-01` pods; `eurusd` and `gbpusd` are
  both Ready and the shard rollout is complete. The acceptance harness gained a `nats` phase
  (containers+nats passed in 248s) and the acceptance engine image default moved to
  `matchengine-raft:k8s-nats-arm64-v1`.
- **2026-11-18** — Profile N direct NATS market-data transport: the engine has a `NatsSink`
  (`market-data-nats` feature, `--market-data-nats-url`/`--market-data-nats-subject-prefix`/
  `--market-data-nats-stream-base`), `market_data_system` has a `NatsSource` (`--nats-url`,
  repeatable `--nats-subject-prefix`/`--nats-stream-base`), and the control plane renders
  `transport.mode: nats` with a canonical `md.<cell>.<feed-group>` subject shared by every service
  that covers a symbol. Snapshot requests use `<prefix>.snapshot.request`; Core NATS plus reset
  snapshots is the lab contract. `k8s_control_plane/deploy/nats.yaml` runs a single-node NATS Core
  server. The local engine/service NATS round-trip and the OrbStack deployment are validated; TLS,
  auth, multi-node NATS and JetStream retention remain production follow-ups.
- **2026-11-17** — Market-data feed hardening and supervisor child restart: the source requests a
  snapshot at startup and retries until `snapshot_seen`; each symbol owns an embedded media driver
  and restarts its driver/client after an idle period; the supervisor now restarts a child when
  only its `marketData` configuration changes (new integration test). The market-data images v5/v6
  were rolled and reverted: on the single-node lab the fast and global subscribers still flip the
  Aeron image, so the services are back on v4 and the fast `fx-sup-01` row can still show waiting
  until a relay/dual-publish or one-subscriber-per-group placement is implemented. nzdusd was
  re-added to both market-data service specs and uses its own group `239.1.2.69:24032`.
- **2026-11-17** — Market-data WebUI links and gateway reachability: the market-data tables
  now link to `spec.websocket.ingress` (for example
  `http://fast-ws-fx-eu-01.match-eu-1.example/`) instead of `http://127.0.0.1:<port>`, and use
  `ws://`/`wss://` consistently. The front door labels the `ingress-nginx` namespace
  `matching.io/role=gateway` so the rendered market-data and engine NetworkPolicies admit the
  controller, and the demo terminal service keeps `websocket.tlsSecret` empty because the front
  door publishes HTTP only. Manager `operator-v80`.
- **2026-11-17** — Control-plane, engine-console and order-selector domains:
  `k8s_control_plane/deploy/web-ingress.yaml` publishes `console.match-eu-1.example` (manager GUI,
  API and per-pod engine-console proxy), `engine.match-eu-1.example` (stable engine-console origin;
  the root redirects to `console.match-eu-1.example/?view=engine`) and
  `orders.match-eu-1.example` (order-system selector; the root redirects to
  `?view=ordersystem`), while each order shard keeps its `users-<n>.orders.match-eu-1.example`
  WebUI. The GUI accepts `?view=engine|ordersystem|marketdata-terminal|marketdata-fast`, so the
  redirects open the intended view. Manager and operator are on `operator-v79`.
- **2026-11-17** — Repeatable operator acceptance harness:
  `scripts/operator-acceptance.sh` drives `run`/`render`/`cleanup` against the live OrbStack fleet
  and asserts rendered templates, readiness, order write/read, explicit leadership transfer,
  digest-pinned image roll and rollback (one-pod-at-a-time replacements plus manager rollout
  percentages), stop/start PVC and book continuity, supervisor zero-impact add/stop/start PID
  continuity, reserved create/drop, cross-shard migration with a non-overlapping `raftIdOffset` and
  rollback, and brownfield adoption without recreating the StatefulSet, PVCs or pods. `render` also
  checks the order-system Deployments/HPAs (one-replica floor, 70% CPU target, `maxUnavailable: 0`
  one-surge rollout and no Deployment `spec.replicas`). The full eight-phase run passed in 889s on
  `operator-v78`; `cleanup` also removes retained acceptance PVCs after the catalog record is gone.
  The harness found and fixed two rollout defects: terminating pods still counted as healthy, so the
  operator could delete a second voter before the first replacement was ready, and the
  `currentRevision == updateRevision` fast path could skip a rollback after an `OnDelete` template
  change. The operator now serializes deletions on the in-flight pod and its Ready replacement, and
  decides from pod revisions/images rather than the status fast path. The control-plane Dockerfile
  fetches dependencies in a cached layer.

- **2026-11-17** — Local ingress path for the demo hosts: `k8s_control_plane/deploy/ingress-nginx.yaml`
  installs one class-less ingress-nginx controller so the rendered order-system and market-data
  Ingresses get an address, and `scripts/ingress-frontdoor.sh` publishes its ClusterIP on the Mac's
  port 80 through an `nginx:alpine` Docker front door (macOS needs root to bind 80; NodePorts are not
  host-reachable). The four **Demo order desk** links, shard health and market-data hosts now load
  directly; the controller is plaintext demo plumbing, not a production gateway.
- **2026-11-17** — Executable shard backup and restore: `backup` captures a `VolumeGroupSnapshot`
  or per-PVC `VolumeSnapshot`s, writes `catalog.json`/`backup.json`/`SHA256SUMS` plus an optional
  etcd snapshot, verifies by restoring and hashing every file, and `restore --drill` repeats the
  check. `restore --apply-crds` performs dependency-aware selective CRD merge without deleting
  unrelated objects; `--restore-volumes` creates prefixed PVCs and verifies checksums. Adds the
  `match-backup` RBAC and runbook.
- **2026-11-17** — Order-system multi-target/user sharding: one arm64 image, `--targets` JSON for
  every engine/symbol, user-ID ranges, `OrderSystem` CRD/renderer/operator/status, four live
  `users-*` shards in Kubernetes, control-plane **order systems** tab, and verified cross-symbol
  orders plus cross-shard rejection and owner checks.
- **2026-11-17** — Order-system HPA and rolling updates: per-shard `autoscaling/v2` HPA with a
  one-replica floor, Deployment replica count left to the HPA, paused scale-to-zero,
  `POST /api/v1/order-systems/{name}/upgrade` with a GUI **upgrade** action, `maxUnavailable: 0`
  one-surge shard rolls, per-shard links to the order-system WebUI (order entry stays in the order
  system; the manager no longer proxies orders), and an architecture diagram that includes the
  order-system tier.
- **2026-11-17** — Native arm64 engine and market-data images; four fast-only shard services plus
  a global terminal service spanning every shard feed; per-feed-group channels and wildcard
  market-data receiver binds; one **market data** GUI view with **terminal** and **fast** sub-tabs;
  stateless `POST /api/v1/market-data-services/{name}/upgrade` with source-shard wire-version
  validation and `GET /api/v1/images?marketDataService={name}`; 5-30 s Aeron re-subscribe watchdog;
  control-plane `operator-v61`, market-data `aeron-arm64-v4`, all services Ready.
- **2026-11-16** — Cluster image inventory and upgrade picker (`GET /api/v1/images`), read-only
  nodes/pods RBAC, simplified **upgrade** tab and separate read-only **preview plan** tab,
  `checked_div` rollout percentage, control-plane CI/MSRV checks, `operator-v35` deployment, and
  the Apex-Matching-Engine review in `docs/THIRD_PARTY_INVESTIGATION.md`.
- **2026-11-14/15** — CRD-backed manager and Lease-elected operator; `match-eu-1` adopted with
  digest-pinned images; containers/supervisor/reserved shards; bootstrap, symbol config and
  membership; one-pod-at-a-time rollouts with leader transfer and per-child quorum; release and
  capacity gates; PVC retention; cross-shard cutover/rollback; live GUI and operational console.
- **2026-11-09/10** — Schema-v11 order types (market-to-limit, trailing, peg, STP), snapshot v11 and
  wire v7; OpenRaft 0.10.0 stable; benchmark regression gate; public conformance/property suites;
  event-cursor and restart coverage.
- **2026-11-06/08** — Dedicated Raft runtime (`RAFT_CORE_WORKERS`), WAL fsync modes and byte-bounded
  appends, async-WAL prototype, local-lease reads as default, write admission control, transport
  metrics, production-configuration decision record.
- **2026-10-29/11-04** — Exact 18-scale `Fixed` migration end-to-end; segmented WAL and snapshot
  storage; gRPC-only Raft transport with PreVote; replicated event log, client dedupe and market-data
  feed/Aeron egress; fee/asset model and third-party review.
- **Earlier 2026** — Order book and matching lifecycle, conformance and randomized tests, fee and
  asset semantics, benchmark baselines, demos (order system, market-data service, Kubernetes control
  plane) and documentation.

Design decisions held: one 18-decimal `Fixed` scale; one symbol per process; plaintext internal
HTTP/gRPC behind a trusted private network, with gateway TLS/user authentication deferred until a
secured public edge and user management exist; event order by `(log_index, ordinal)` only; no arena
allocator on the apply path.
