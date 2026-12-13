# Options ledger: performance, latency, deployment and scalability review

Date: 2026-12-12
Scope: `options_ledger/`, plus the directly coupled BFF (`order_system/`) and control-plane
(`k8s_control_plane/`) paths that fan into it. This is a **review report only**; no source code was
changed as part of the review. Findings below are from the source, with the current 146-contract
quickstart as a scale reference (295 worker children, ~50 mCPU after the 2026-12-12 cadence
tuning).

Severity guide: **P0** correctness/data-loss risk, **P1** production performance/scale blocker,
**P2** important optimization or operability issue, **P3** follow-up/hardening.

## Executive summary

1. **P1 — the risk sweep is `O(contracts × all positions)` per tick and per-contract.** Every
   `options-risk` child reads its contract, mark, and then pages the **global** position table,
   filtering to its own contract in-process. It also makes one account-health RPC per short
   position. At 1M positions and 100+ contracts this becomes a full-table sweep hundreds of times
   per second. A contract-scoped index/read and a batched per-cell risk worker are the highest-value
   fixes.
2. **P1 — OI/risk reads are full-table scans under the write lock.** `contract_risks()` scans every
   position to recompute OI, and the JSON read API executes that work while holding the same state
   lock used by writes. OI reads and other large reads can therefore block applies.
3. **P1 — hot reads are leader-only and JSON-encoded.** Every read goes through `with_leader`, and
   hot read paths use JSON (`read_json`), not postcard. There is no follower read mode, so all risk,
   position, OI, account and mark traffic lands on one voter.
4. **P1 — one process per contract per worker type is the dominant idle cost.** The combined
   supervisor runs `2 × contracts + 3` children, plus each child's gRPC channels and runtime
   threads. The 1,024-child hard cap is a deployment failure at ~500 contracts, not a scale-out
   mechanism. Batch risk/expiry work by cell instead of process-per-contract.
5. **P1/P2 — a BFF symbol lookup can fan out to one RPC per options target.**
   `options_backend_by_symbol` walks every options backend and calls `options.contract()`; with only
   a 1 s spec TTL, one request can cause up to 146 ledger reads (and that is repeated on cache miss).
6. **P2 — LiveContract target-file annotation is quadratic in the number of contracts.** Both
   renderers scan all `LiveContract`s for each binding. Build a `(target, contract)` lookup map once
   per render.
7. **P2 — snapshots clone the entire state under the write lock.** One full-state clone per snapshot
   pauses applies and costs peak memory; at large account/position counts this becomes the dominant
   periodic stall.
8. **P2/P3 — console/read paths still sort or collect unbounded histories.** Liquidation decisions,
   global outbox pages, orders and accounts are collected and sorted before truncation. These are
   bounded at the API, but the work is unbounded by state size.

## Findings

### P1 — risk sweep scales with total positions, not the contract's positions

Evidence:

- `options_ledger/src/risk_close.rs:130-172` — each tick reads the cached spec, the contract risk
  mark, and then pages `positions_page` from `(0, 0)` to the end. Only after the RPC does it test
  `view.position.contract != self.config.contract` and `size >= 0`.
- `options_ledger/src/state.rs:491-501` — `positions_page` iterates the global `user_positions`
  BTreeSet and returns views ordered by `(user, contract)`. There is no contract filter.
- `options_ledger/src/risk_close.rs:162-172` — one additional `risk(user, contract)` RPC per short
  position.

Impact:

- With `C` contracts and `P` open positions, every risk tick can issue `C × ceil(P / page_limit)`
  position-page reads plus up to `C × shorts` health reads. All those reads hit the leader and hold
  the state lock.
- The current lab's one position hides the cost. At production position counts this is the largest
  correctness-safe but performance-blocking path in the worker tier.

Recommended fix:

1. Add a derived `(contract, user)` index (the same pattern as the existing `user_positions`
   index) and a `positions_by_contract:<contract>:<start_user>:<limit>` read. The risk worker should
   page only its contract.
2. Prefer a **single risk worker per cell** that sweeps contracts from one shared mark/checkpoint
   snapshot. Keep per-contract children only as a fallback/small-chain mode.
3. Batch account-health reads for candidates, or evaluate health from a replicated per-account
   checkpoint rather than an RPC per short position.

Acceptance: risk sweep cost is independent of unrelated contracts' positions; at 1M positions one
contract's sweep stays bounded by that contract's positions.

**Status 2026-12-12 (#57a):** the `(contract, user)` index and
`positions_by_contract:<contract>:<start_user>:<limit>` read are implemented, and `options-risk`
now pages that read instead of the global `positions_page`; the state validates both derived
indexes. The batched per-cell process is #57e (implemented; see the worker-model finding below). Live: 295/295 children and the 146/146 chain
stay healthy; idle supervisor CPU ~31–35m (was ~47–52m) and the ledger ~12m in the 60 s window
after the roll.

### P1 — OI/risk reads are full scans under the write lock

Evidence:

- `options_ledger/src/state.rs:522-542` — `contract_risks()` walks every open position and rebuilds
  OI/counts per contract.
- `options_ledger/src/store/state_machine.rs:407-408` — it executes under `inner.lock()`.
- `options_ledger/src/api.rs:466-497` — the JSON read endpoint exposes it as `contract_risks`, used
  by the BFF OI projection (`order_system/src/eapi.rs:1057`).

Impact:

- OI is a public, polled read. Each call is `O(total open positions)` and blocks writes while the
  lock is held. With high OI traffic or large positions, apply latency grows.
- The same pattern exists for `positions_page` and other view builders that clone specs/positions
  under the lock.

Recommended fix:

1. Maintain OI/position counters incrementally on position updates (like the perp ledger's
   incremental OI index), so `contract_risks()` is a read of precomputed rows.
2. Compute and JSON-encode the view outside the state lock (clone an `Arc` snapshot or move to an
   `RwLock`), rather than holding a write-serializing mutex during large scans.
3. Add metrics for read-lock wait time and OI read duration; include them in the load test.

**Status 2026-12-12 (#57b):** the state now maintains a derived per-contract
`(open_interest, open_positions)` counter on position create/update/close/liquidation/settlement
and rebuilds it on load; `contract_risk()` and `contract_risks()` read that counter instead of
scanning positions, and the JSON read handler encodes the returned rows after the lock is
released. Read-lock metrics and the remaining per-user history pages are #57f. Live: image
`oi57b`, 295/295 children, 146/146 chain, `/eapi/v1/openInterest` returned OI 1 for
`QQQ-261225-650-C` (contract 11).

### P1 — read traffic is leader-only and JSON-encoded

Evidence:

- `options_ledger/src/client.rs:262-276` and `:698-711` — reads use `with_leader`, and `read_json`
  serializes/deserializes JSON. There is no `PreferFollower`/read-index equivalent here.
- `options_ledger/src/api.rs:466-497` — reads are JSON payloads; writes are versioned postcard.

Impact:

- All workers (risk, expiry, BFF, market-data/OI, console) send every read to one voter, and pay
  JSON encode/decode costs on both sides. Follower capacity is unused for reads.
- `min_seq` protects read-your-writes but also means a lagging follower cannot be used for those
  reads.

Recommended fix:

1. Add a follower read mode with the same applied-sequence barrier used by the spot ledger, keeping
   leader fallback for stale followers.
2. Use postcard for high-frequency internal reads (positions, marks, risk checkpoints), keeping JSON
   only for the external console/API. Do not change the external JSON contract silently.
3. Keep the leader for writes and strong reads, but move periodic OI/risk/position reads off it.


**Status 2026-12-12 (#57c):** `ReadRequest.binary` now returns postcard for the hot contract,
position, risk, mark, checkpoint, OI and open-order reads; the default remains JSON for operator/UI
consumers. `OptionLedgerClient` tries a member set first (follower-preferred), follows a stale
follower's leader hint, and keeps `min_seq` read-your-writes. A JSON fallback keeps a new client
usable against a mixed-version voter. External/admin reads remain leader-routed. The lab options
ledger is a single voter, so follower behavior is covered by the three-voter `options_ha` test.
Live: options ledger `follower57c` + BFF `follower57c`, 295/295 children and the 146/146 chain;
the new BFF was first rolled against the old ledger and the JSON fallback kept OI serving, then the
binary path was exercised after the ledger roll.

### P1 — process-per-contract worker model and its deployment ceiling

**Status 2026-12-13 (#57e):** implemented. `options-risk` and `options-expiry` accept a repeated
`--contract` list and run every contract in one process; `options-expiry` reads per-contract terms
from the rendered `expiry-N.json` (`--contracts-file`). The supervisor renders one batched expiry
and one batched risk child per cell (5 children for the 146-contract quickstart instead of 295),
with `spec.workers.contractsPerWorker` as an optional shard knob. The supervisor stops/starts at
most `rolloutBatch` (default 8) changed children per reconcile tick; `options-expiry` child names
carry the per-cell file fingerprint so a rotation replaces only that child. The 1,024-child cap
remains a pathological-config safety net, not the ~500-contract operating limit.

Evidence:

- `k8s_control_plane/src/render.rs:6555` — `OPTION_SUPERVISOR_MAX_PROCESSES = 1024`.
- `k8s_control_plane/src/render.rs:7076-7088` — children = `contracts × (expiry + risk) + 3`; over
  the cap the render errors and asks for manual cell splitting.
- `docs/options/OPTIONS_SYSTEM_DESIGN.md` worker table — one combined worker pod per cell.

Impact:

- The current 146-contract cell runs 295 children and hundreds of threads/gRPC channels. The
  supervisor process itself is cheap; the cost is per-child polling, channel count and scheduler
  overhead. It also creates a large restart burst on every image/config roll.
- The hard cap is a deployment failure at roughly 500 contracts, not an automatic scale-out path.
- A single combined pod is one failure domain; a pod restart restarts every worker, which can stall
  ingestion and risk decisions at once.

Recommended fix:

1. Introduce **batched workers** (one risk process and one expiry process per cell, iterating
   contracts in-process). Keep per-contract mode for isolation/diagnostics.
2. Roll workers in bounded batches (or per component) instead of restarting all children at once.
3. Make cell sharding by underlying/capacity explicit and automatic before the 1,024-child limit,
   instead of relying on a render-time error.

### P1/P2 — BFF symbol resolution fans out to one RPC per options target

Evidence:

- `order_system/src/state.rs:2906-2929` — `options_backend_by_symbol` iterates every options
  backend and calls `options.contract()` for each until it finds a match.
- `order_system/src/options_flow.rs:118-149` — `contract()` has only a 1 s cache TTL.

Impact:

- On a cache miss, one symbol-scoped request can issue up to 146 ledger reads serially. Under
  multiple terminal users or `/eapi/v1` traffic this multiplies ledger load and adds avoidable
  latency.

Recommended fix:

1. Build the symbol→target map from the target catalog (which already has `optionsContract`,
   `optionsTarget`, expiry and strike) instead of probing every backend.
2. Cache the contract spec per backend for a longer, explicitly invalidated period, or share the
   chain view rather than re-reading every spec.


**Status 2026-12-12 (#57d):** the operator now writes `optionsExpiryTs`, `optionsStrike` and
`optionsRight` into each dynamic options target. The BFF derives the canonical
`UNDERLYING-YYMMDD-STRIKE-C/P` symbol once per backend and matches the requested symbol locally
before any ledger call; only legacy targets without the terms use the old per-backend contract
probe. A unit test uses a dead ledger address to prove the catalog path performs no read. Live:
target file revision 374 carries the three fields; control plane/BFF `catalog57d`;
`/eapi/v1/depth` and `/ticker` for `QQQ-261225-650-C` return 200 and an unknown strike returns 400.

### P2 — LiveContract annotation is quadratic

**Status 2026-12-13 (#57g):** implemented. `live_option_targets` builds one
`HashMap<(contract, target), &LiveContract>` per render and both the options target ConfigMap and
the BFF `optionsDiscovery` renderer use O(1) lookups. The rendered documents are unchanged (the
quickstart phase/chain-revision test still passes).

Evidence:

- `k8s_control_plane/src/render.rs:6063-6078` — `option_ledger_targets_config` does
  `live_contracts.values().find(...)` for every contract.
- `k8s_control_plane/src/render.rs:3156-3161` — the BFF options target renderer does the same.

Impact:

- At 146 contracts this is trivial, but it is `O(contracts × live_contracts)` on every reconcile and
  will matter at thousands of contracts.

Recommended fix: build one `BTreeMap<(target, contract), &LiveContract>` per render and use O(log N)
lookups (or O(1) with a hash map).

### P2 — full-state snapshot clone

**Status 2026-12-13 (#57f):** implemented with copy-on-write state. `Inner.state` is an
`Arc<OptionState>`; the snapshot builder clones the Arc under the lock (measured **2 µs** at 100k
positions) and encodes the immutable view in `spawn_blocking`. A write that lands while the encode
holds the Arc pays a one-time state copy, measured at **8.1 ms** for 100k positions; without the
overlap the copy is avoided entirely. The prior design copied the full state under the lock on
every snapshot. `/metrics` now exposes `options_snapshot_count`,
`options_snapshot_last_{duration_ms,clone_us,encode_ms,write_ms,bytes}`,
`options_apply_cow_clones` and `options_apply_cow_last_us`. Measured 100k-position snapshot: 170 ms
total (2 µs clone + 130 ms encode + 38 ms write), 6.28 MB. Encode/write remain off the apply lock.

Evidence:

- `options_ledger/src/store/state_machine.rs:494-503` — `inner.state.clone()` under the lock, then
  encoding outside it.

Impact:

- A snapshot periodically clones the whole ledger. At large state, that is a write pause and a peak
  memory spike; it also makes snapshot cadence a scale-sensitive knob.

Recommended fix:

1. Use structural sharing / an immutable `Arc` state snapshot so the clone is cheap, or move to
   incremental state snapshots.
2. Measure snapshot duration and apply stall at 100k/1M positions; expose them in metrics and the
   capacity plan.

### P2/P3 — unbounded history collection/sort before truncation

**Status 2026-12-13 (#57f):** implemented indexes for the console/history reads.
`liquidations_for_user` iterates a derived newest-first `(created_seq, decision_id)` per-user set;
`orders_page` iterates a global newest-first order index; `pending_outbox` iterates a global
oldest-first pending-outbox set (the target-indexed dispatcher path is unchanged); `accounts_page`
reads the now-`BTreeMap` account table directly; and `settlements_for_user` uses a per-user
contract set. None of these pages scans the full map or sorts before truncation.

Evidence:

- `options_ledger/src/state.rs:508-516` — `liquidations_for_user` clones all decisions for the user,
  sorts them, then truncates.
- `options_ledger/src/state.rs:944-997` — `pending_outbox_page` with no target collects and sorts
  all pending records; the dispatcher's target-indexed path is already better.
- `options_ledger/src/state.rs:455-463` and `:474-485` — orders and accounts are collected and
  sorted before the limit.

Impact:

- These are console/status reads, not matching hot paths, but they grow with state size and can
  block applies if the console is polled.

Recommended fix: per-user newest-first liquidation index, bounded outbox/orders/accounts pages from
an index rather than collect-sort-truncate.

## Deployment and scaling notes

- **Single-writer per underlying.** Every intent, bind, fill batch, claim and checkpoint is one Raft
  group. Throughput and read load concentrate on that group's leader. Capacity should be split by
  underlying (and later by user/contract ranges) before relying on vertical scale.
- **Combined worker pod is a blast-radius multiplier.** A ledger or worker-supervisor image roll
  restarts hundreds of children and can pause every target's event application. The changed-child
  hot-replace path now handles args/config changes without a pod restart; use it for configuration,
  but do not rely on it for image rolls.
- **Single-voter lab topology is not production HA.** The quickstart options ledger is one voter and
  one worker pod. Production needs the 3-voter cell plus a documented roll/drain plan; the pending
  #54-S4/S5 rotation and failure drills are the right place to prove it.
- **Connection fan-in.** Each child keeps its own leader-aware client/channel. Batching workers
  reduces both process count and gRPC channel count, which also reduces keepalive traffic and leader
  connection pressure.
- **Replicated writes at phase transitions.** A large chain can submit many per-contract status
  transitions around listing/cutoff. Consider a bounded batch of phase changes per cell/epoch, with
  metrics for peak apply time.

## What is already in good shape

- Ordered, idempotent `ApplyOptionEvents` with `(target, log_index, ordinal)` dedupe and per-page
  batching.
- Replicated claim/lease outbox and deterministic dispatcher keys; the target-file hot-reload path
  avoids worker rollouts.
- 30 s contract-spec caches in expiry/risk and the settled short-circuit in expiry.
- Retention caps and archive-before-prune, per-user order/position indexes, bounded outbox target
  pages, and the options risk/expiry close-only gates.
- Supervisor's new changed-child replacement: config edits no longer require a pod restart.

## Suggested order of work and acceptance checks

1. **Contract-scoped positions read + per-cell risk sweep** (P1). Add `(contract, user)` index and
   batched worker. Verify risk sweep time does not grow with unrelated positions.
2. **Incremental OI and lock-free read views** (P1). Make `contract_risks()` a counter read and move
   large view construction/JSON encoding off the write lock.
3. **Follower reads and binary internal reads** (P1). Keep `min_seq` semantics; measure leader CPU,
   read p99 and follower lag before/after.
4. **BFF symbol→target catalog** (P1/P2). Remove per-backend RPC probing; test with 146 targets and
   a cold cache.
5. **Batched worker supervisor** (P1/P2). One risk and one expiry process per cell; bounded roll
   batches; remove the ~500-contract hard-stop as a routine operating condition. **Done
   (#57e, 2026-12-13).**
6. **Cheap snapshots and indexed history pages** (P2). Measure snapshot/apply stalls at 100k/1M
   positions and replace collect-sort-truncate reads. **Done (#57f, 2026-12-13); measured at
   100k positions; 1M remains a larger-memory rerun of the same test/metrics.**
7. **Control-plane O(1) annotation** (P2). Small, isolated render change with a regression test.
   **Done (#57g, 2026-12-13).**

Useful load tests: 100k and 1M positions, 100+ contracts, 10k BFF OI requests/s, and a worker/ledger
image roll during a fill burst. Record leader apply p99, read p99, lock wait, CPU per contract, gRPC
channels, snapshot duration, and recovery time.
