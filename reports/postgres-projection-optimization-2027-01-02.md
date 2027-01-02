# PostgreSQL read/write path review and optimization — 2027-01-02

- **Scope:** the PostgreSQL projection schema, the spot/perp projectors, the BFF history read store,
  the indexes they depend on, and the lab PostgreSQL instance used by `match-quickstart`.
- **Method:** code and schema audit, PostgreSQL 16 catalog/statistics queries, 60-second write-rate
  measurement, `EXPLAIN (ANALYZE, BUFFERS)` on the live BFF query shapes, local PostgreSQL 16
  integration tests, and a local queue-of-queues-style write batching implementation.

## Executive summary

The dominant write problem was **commit and statement granularity**, not raw database capacity. In a
60-second live measurement the projectors inserted ~7,371 journal rows into only ~903
checkpoint-updating transactions — about **8 entries per transaction** despite a configured feed
page limit of 512. Each entry still issued per-row SQL for current-state and history tables.

At the same time, two read queries were pathologically slow:

1. The spot `allOrders` filled-notional subquery omitted `target_id`, so it could not use the
   existing `spot_fills_order_idx (stream, target_id, order_id)` and scanned the stream's fills per
   returned order. A live `EXPLAIN ANALYZE` for the busiest user timed out at 10 seconds.
2. `myTrades?orderId=` / `userTrades?orderId=` had no order-sequence index. The planner scanned a
   user's full fill history: **167 ms / 4,407 buffers** for spot and **1,909 ms / ~1,596 reads**
   for perp at the measured points.

Both are fixed. The BFF now passes the target key into the filled-notional lookup (the same query
measures ~57 ms for 101 orders), and the fill tables have per-user order-sequence indexes. The
income cursor comparison was also changed from text concatenation / `lpad` to a numeric
`(time_ms, trade_id)` range so the time index is usable without a non-sargable string filter.

The write path now uses a bounded **page accumulator** (L0) feeding **per-table collapsed row
lanes** (L1). One transaction covers many feed pages; journal, entry and fill batches use multi-row
inserts; changed current-state/history rows are collapsed to their final value and ledger sequence
per key and written with one `jsonb_populate_recordset` statement per table per bounded chunk.

The rollout confirmed the write improvement. In a second 60-second window with essentially the same
journal volume (7,371 → 7,585 rows, +2.9%), projector checkpoint commits fell **903 → 216/min**
(-76.1%), raising journal rows per projector transaction from **8.2 to 35.1**. Updates across the
current-state/history tables and checkpoints fell **8,578 → 2,742/min** (-68.0%). The live spot
`allOrders` query completed in 55 ms instead of timing out at 10 s, and the order-filtered fill
lookups used the new indexes at 0.16 ms (spot) and 0.20 ms (perp).

## Baseline evidence

### Live database shape

- `pg_database_size`: **8,671 MB**; `shared_buffers=64MB`, `work_mem=4MB`,
  `maintenance_work_mem=64MB`, `max_connections=50`, PostgreSQL 16.16.
- Largest relations: `perp_ledger_entries` 2,249 MB, `perp_ledger_journal` 2,134 MB,
  `ledger_entries` 1,444 MB, `ledger_journal` 1,190 MB; history tables were 506 MB
  (`perp_order_history`) and 447 MB (`spot_order_history`), roughly half indexes.
- The live PVC declares only **2 GiB**, while the hostPath volume reports 8.8 GB of data and
  ~53.8 GB free on the node filesystem. The local-path provisioner is not enforcing the declared
  capacity. This is an operational risk (and makes the 2 GiB manifest misleading), not a reason to
  avoid small indexes, but the volume deserves an explicit quota/expansion plan.

### Measured write rate, 2027-01-02 00:56:53–00:57:53 UTC

| Metric | Measured |
|---|---:|
| Database transactions | 34.0/s |
| Journal rows inserted | 7,371/min (~123/s) |
| Projector checkpoint updates | 402 spot + 501 perp /min (~15/s) |
| Average entries per projector commit | **8.16** |
| `perp_order_history` | 109 inserts, **2,211 updates** /min |
| `spot_order_history` | 160 inserts, **1,076 updates** /min |
| `ledger_orders` | 160 inserts, 916 updates, 160 deletes /min |
| `order_intents` | 160 inserts, 916 updates, 160 deletes /min |
| `dispatch_outbox` | 160 inserts, 1,618 updates /min |
| `account_balances` | 120 inserts, 938 updates, 120 deletes /min |

The identical current-state counts for `ledger_orders` and `order_intents` show that every order
delta is written twice into two representations. There is no application consumer of either table
in this repository outside the projector and its tests; the public read model is `LiveContract` and
the BFF history tables. Changing that contract needs an explicit downstream decision, so it remains
an optimization opportunity rather than a silent schema removal.

### HOT-update efficiency

`perp_order_history` had 63.4% HOT updates, `spot_order_history` 53.7%, `ledger_orders` 56.8% and
`dispatch_outbox` 54.2%. Indexes on frequently changing columns (for example
`ledger_orders_stream_target_state_idx` and `dispatch_outbox_stream_pending_idx`) prevent HOT on
some updates. The new batching reduces the number of updates first; fillfactor/index-removal tuning
is listed below as a follow-up because it needs a rewrite or a longer observation window.

### Index usage observations

- `ledger_orders_stream_target_state_idx`: 42 scans, 19 MB.
- `order_intents_stream_client_key_idx`: 33 scans, 39 MB.
- `dispatch_outbox_stream_pending_idx`: 38 scans, 4.4 MB.
- `perp_fills_user_event_idx`: 4 scans, 29 MB.
- `outbox` / `reconciliation_breaks` indexes had zero scans because those tables are currently empty.

These are candidates for removal or partial/covering redesign **only after** confirming downstream
readers; the history-query indexes (user/time and user/sequence) are used by the BFF paths and were
kept.

### Live read plans

| Query | Baseline |
|---|---|
| Spot `allOrders`, 101 orders, busiest user | timed out at 10 s; query planner estimated 1.28B cost due to the unfiltered filled-notional subquery |
| Spot fills, user's page | 0.69 ms, 19 buffer hits |
| Spot fills filtered by `orderId` (order_sequence) | 167.3 ms, 4,407 buffer hits |
| Perp fills filtered by `orderId` | 1,909.8 ms, ~1,596 reads, 24.8 ms planning |
| Perp income page with time/trade cursor | 0.269 ms on the sampled cursor; the cursor predicate itself was a text concatenation filter |

## Changes

### 1. Bounded page batching and per-table row lanes

New modules `ledger/src/projector_batch.rs` and `perp_ledger/src/projector_batch.rs` implement the
two-level batching pattern from `docs/QUEUE_OF_QUEUES.md` for the PostgreSQL projectors:

- **L0 — page accumulator:** `ProjectorConfig` gains `commit_max_entries` (default 1024),
  `commit_max_bytes` (default 4 MiB, approximate) and `commit_max_age_ms` (default 1000). A
  single-stream projector is one lane; it may prefetch pages up to the entry/byte bound and waits
  out the age bound before committing. The ledger remains the durable queue, so a reconnect or
  crash discards only in-memory pages and the checkpoint stays behind.
- **L1 — per-table lanes:** `WriteBatch` collapses repeated keys across every entry in the batch to
  the final value and the sequence that produced it. This removes repeated upserts of the same
  order/hold/account/outbox row and preserves `last_seq` semantics.
- Journal and entry payloads, plus fill legs, are inserted in multi-row batches. Mutable rows and
  history upserts use `jsonb_populate_recordset(NULL::table, $1::text::jsonb)` with explicit column
  lists and `ON CONFLICT` clauses; tombstones use explicit batched deletes.
- Batch chunks are capped at 500 rows per JSONB statement. Journal idempotency remains keyed by
  `(stream, ledger_seq, entry_no)`; a rewound checkpoint is checked against existing payload hashes
  before the checkpoint can advance.
- Snapshot replacement collapses to five stream deletes plus batched current-state/history upserts;
  perp snapshots remain append-only upserts with fills left untouched.

The projector binaries expose `--commit-max-entries`, `--commit-max-bytes` and
`--commit-max-age-ms`. All four quickstart projector Deployments set 1024 / 4194304 / 1000.

### 2. Read SQL fixes

- `order_system/src/history_projection.rs`: the spot filled-notional subquery now includes
  `f.target_id = o.target_id`, letting `spot_fills_order_idx` satisfy the lookup. The same row's
  target is already part of every reads scope.
- The income page cursor is parsed into numeric `time_ms` and `trade_id`; the SQL imposes the
  index-friendly `time_ms <= cursor_time` bound and uses a numeric tie-break instead of
  concatenating/lpad'ing text. Malformed cursors fall back to no cursor filter.
- Added explicit spot/perp per-user, per-order fill indexes in new migrations:
  `spot_fills_user_order_idx` and `perp_fills_user_order_idx`. Both include the time/trade ordering
  columns used by the existing page query.

### 3. Test fixture correction

The env-gated `order_system` history PostgreSQL test built two spot fills with the same
`order_sequence` but expected sequences 10 and 11. The fixture now sets each fill's
`order_sequence` to its order id, matching the test's existing assertions and the fixture intent.
This was exposed only when the env-gated test was run against a real PostgreSQL instance.

### 4. Docs and manifest

Updated `docs/QUEUE_OF_QUEUES.md`, `ledger/README.md`, `perp_ledger/README.md`, and the quickstart
projector manifest/tests. `docs/API_REFERENCE.md` remains the read API contract and needed no
route or field change.

## Tests and validation

- PostgreSQL 16 integration tests against a local pinned container:
  - spot: atomic rollback, replay conflict, snapshot replacement, idempotent replay, exact decimals,
    and journal/entry counts;
  - perp: history writes, snapshot resync, fills and transfers;
  - BFF history read test over projected spot/perp rows.
- Unit tests: ledger 187, perp-ledger 174, order-system 256 passed plus 2 env-gated ignored (258
  collected) and the drain test; new batch-collapse, accumulator policy and read-SQL tests included.
- `cargo clippy --all-targets --locked -- -D warnings` passed for ledger, perp-ledger and
  order-system, and `cargo fmt --check` passed. `k8s_control_plane` passed fmt, clippy, 485 library
  tests, 9 CLI tests, 5 backup-bundle tests, 5 backup-CronJob tests and 21 quickstart tests,
  including the projector batching argument assertions.
- Rust 1.95 `cargo check --all-targets --locked` passed for `k8s_control_plane`, ledger,
  perp-ledger and order-system. All four CI kustomize render targets passed, with the production
  overlay rendered using template digests after temporarily creating its gitignored patch.
- `python3 scripts/check-docs.py`, `python3 scripts/check-pins.py`, `git diff --check`.

## Rollout and live verification

### Rollout

- Built `matchengine-ledger:0.5.0-pgbatch1`, `matchengine-perp-ledger:0.5.0-pgbatch1` and
  `matchengine-order-system:0.5.0-pgbatch1`. The four projector Deployments are raw manifests, so
  they were patched directly in `match-quickstart`; the BFF was upgraded through
  `POST /api/v1/order-systems/quick-orders/upgrade` (manager returned `changed=true`).
- The spot projector rollout started at 01:46:51Z; both spot projectors were connected by
  01:47:04Z. The perp rollout started at 01:47:11Z and both perp projectors connected by
  01:47:21Z. The BFF upgrade request was made at 01:48:42Z and the Deployment reached 3/3 Ready.
- All four projectors and all three BFF replicas are Ready with **zero restarts**, on the tags above.
  `quick-orders` is 3/3 ready under its HPA. No old-version target pods remain.
- Manager `/api/v1/health` is `ready=true`, `errors=0`, `warnings=18` (same count as before this
  rollout), operator `ok`, and 17/17 CRD watches healthy.

### Schema migration

- `spot_fills_user_order_idx` was built first. The ordinary (non-concurrent) `CREATE INDEX` inside
  the startup migration took about 10 seconds; concurrent projector writes briefly waited on the
  table lock. The new pods logged connection retries while the migration advisory lock was held,
  then all four logged `projection database connected` from their existing checkpoints:
  `quick-spot-ledger` 68,855,895, `quick-spot-ledger-1` 122,514,106, `quick-perp-ledger` 31,667,586
  and `quick-perp-ledger-1` 27,561,444.
- Both indexes exist in the live database: `spot_fills_user_order_idx` is 38 MB and
  `perp_fills_user_order_idx` is 18 MB. The write pause was temporary and the checkpoints resumed;
  the blocking DDL behaviour is recorded as a follow-up below.

### Write measurement

Measured from PostgreSQL statistics with the same queries as the baseline:

| Metric | Baseline, 00:56:53–00:57:53Z | After, 01:49:44–01:50:44Z | Change |
|---|---:|---:|---:|
| Journal rows inserted | 7,371 /min | 7,585 /min | +2.9% workload |
| Projector checkpoint UPDATEs | 903 /min | 216 /min | **-76.1%** |
| Spot checkpoint UPDATEs | 402 /min | 99 /min | -75.4% |
| Perp checkpoint UPDATEs | 501 /min | 117 /min | -76.6% |
| Journal rows per projector transaction | 8.16 | 35.1 | **4.3×** |
| Selected projection-table updates | 8,578 /min | 2,742 /min | **-68.0%** |
| Database `xact_commit` (all clients)* | 2,042 /min | 245 /min | -88.0% |

\* The whole-database commit count is context, not attribution: the post window had little BFF
read traffic, so non-projector commits dropped from 1,139 to 29/min. Projector commits are counted
from `pg_stat_user_tables.n_tup_upd` on the two checkpoint tables, one per committed batch.
Journal volume is the sum of `n_tup_ins` changes on `ledger_journal` and
`perp_ledger_journal`; the post window's checkpoint sequence advance (7,585) matched that total.

Per-table row updates fell while the event volume stayed comparable:

| Table | Baseline /min | After /min | Change |
|---|---:|---:|---:|
| `perp_order_history` | 2,211 | 636 | -71.2% |
| `spot_order_history` | 1,076 | 463 | -57.0% |
| `ledger_orders` | 916 | 303 | -66.9% |
| `order_intents` | 916 | 303 | -66.9% |
| `dispatch_outbox` | 1,618 | 410 | -74.7% |
| `account_balances` | 938 | 411 | -56.2% |

The four projectors settled at 3.6 commits/s across the 60-second window, consistent with four
one-second age-bounded lanes rather than the previous 15.05 commits/s of small feed pages.

### Read paths

The live `EXPLAIN (ANALYZE, BUFFERS)` plans share the exact query shape used by the BFF where
possible. Buffer counts are shared hits plus reads reported at the plan root.

| Query | Baseline | Live after rollout |
|---|---|---|
| Spot `allOrders`, 101 orders, `quick-spot-ledger-1` target 6 user 1000 | timed out at 10 s | **55.0 ms**, planning 9.2 ms, 371 buffers; each of the 101 filled-notional lookups uses `spot_fills_order_idx` |
| Spot fills filtered by `order_sequence`, 6 matching rows | 167.3 ms, 4,407 buffer hits | **0.160 ms**, 41 buffers; uses `spot_fills_user_order_idx` |
| Perp fills filtered by `order_sequence`, 5 matching rows | 1,909.8 ms, ~1,596 reads, 24.8 ms planning | **0.200 ms**, 182 buffers, 3.9 ms planning; uses `perp_fills_user_order_idx` |
| Perp income page bounded by a numeric `(time_ms, trade_id)` cursor | 0.269 ms on a differently sampled cursor; predicate was text concatenation | **0.513 ms**, 30 buffers; uses `perp_fills_user_time_idx` with `time_ms <= cursor` in `Index Cond` |

The income latency is not an apples-to-apples speedup (different cursor and user); the fix is that
the cursor now appears as a time seek instead of a non-sargable string comparison.

End-to-end BFF checks against the live cluster returned HTTP 200:

| Endpoint | Result | Wall time |
|---|---|---:|
| `/api/v3/allOrders?symbol=gbpusd&userId=2&limit=101` | 101 rows, `X-Has-More: true` | 38.9 ms |
| `/api/v3/myTrades?symbol=gbpusd&userId=2&orderId=4307325&limit=10` | 2 rows | 25.9 ms |
| `/fapi/v1/userTrades?symbol=btcusdt-perp&userId=6&orderId=7074192&limit=10` | 2 rows | 16.6 ms |
| `/fapi/v1/income?symbol=btcusdt-perp&userId=6&limit=50` | 50 rows with `X-Next-Cursor` | 16.7 ms |

Following the income `X-Next-Cursor` returned another 50-row page with no overlap; every row on the
second page was at or below the first page's oldest timestamp, continuing the descending order.

## Remaining optimization opportunities

1. **Prepared statements for BFF history reads.** `tokio-postgres` re-prepares dynamic SQL on every
   call; the complex perp fill query measured ~25 ms planning time. Caching `Statement` objects per
   pooled connection would remove repeated Parse/planning round trips. A generic-plan policy must
   be tested because the current cursor predicates benefit from parameter-specific plans.
2. **HOT/fillfactor tuning.** After the batching change has run for a window, set fillfactor on the
   history/current tables whose indexed columns rarely change, or remove/rewrite the low-use
   current-state indexes that block HOT. Do not rewrite large tables during a live rollout.
3. **Remove or narrow the duplicate `order_intents` writes and low-use current-state indexes** once
   downstream readers are confirmed. `order_intents` currently receives the same per-entry order
   deltas as `ledger_orders`, doubling upsert work.
4. **History table growth and journal retention.** Journal/entry tables account for ~7 GB of the
   8.7 GB database. The #38b journal rebuild/retention design is still relevant; batching reduces
   per-row overhead but does not reduce retained bytes.
5. **PostgreSQL capacity and buffer sizing.** The declared 2 GiB PVC is smaller than the measured
   8.8 GB data directory and the 64 MB shared-buffer setting is tiny for an 8.7 GB working set.
   Align the manifest/PVC and tune `shared_buffers` within a higher pod memory limit.
6. **Test-stream hygiene.** The live database contains leftover `bff-*` and `test-*` streams from
   earlier integration runs; a cleanup/isolation policy would keep production projections clean.
7. **Blocking index migration.** `CREATE INDEX` runs inside the projector's startup migration
   transaction. That was fine for this 10-second spot build, but a larger history table would hold
   a table lock during the build. Add a `CREATE INDEX CONCURRENTLY` path (outside the migration
   transaction) or schedule index migrations in a maintenance window before building indexes on
   tables of this size in production.
