# Market-data system audit — 2026-11-30

## Scope and verdict

Audited `market_data_system/` and its rendered deployment path in `k8s_control_plane/`, with emphasis on WebSocket/API abuse, async correctness, ingestion recovery, TDengine history, leases, REST tail, deployment controls, tests, and observability. The audit itself changed no production source; subsequent remediation is recorded separately under “Remediated findings (history)” and in `TODO.md`. The pre-existing modification to `market_data_system/benches/ws_fanout.rs` was left untouched by the audit; neither the fan-out benchmark nor the soak/stress workload was run as part of the audit. The separate `docs/MARKET_DATA_FANOUT_STRESS_2026-11-30.md` report appeared during the audit and was read only as corroborating context; the original findings below remain based on code, existing tests, and the isolated probes listed here.

**Current verdict: request changes before treating the implementation as production-ready.** The original audit found 4 blocking, 37 important and 7 suggestion-level findings. Commit `eedf9e1` remediates all four blocking findings, MDS-I18 and MDS-SQL05; the 2026-12-01 working tree additionally remediates MDS-I01, MDS-I02, MDS-SQL03, MDS-SQL08, MDS-SQL09, MDS-I06, MDS-I07, MDS-I08, MDS-I19 and MDS-SQL04. **25 important findings and 7 suggestions remain open** (23 after the 2026-12-03 #19 pass). Remediated findings are preserved under “Remediated findings (history)” rather than counted as active work.

**Remediation status (2026-12-01):** MDS-B01–B04, MDS-I18 and MDS-SQL05 are fixed in commit `eedf9e1`; MDS-I01, MDS-I02, MDS-SQL03, MDS-SQL08 and MDS-SQL09 are fixed in the 2026-12-01 working tree. All are covered by regression tests and were deployed to the OrbStack lab on TDengine 3.3.6.13 (`matchengine-marketdata:history-arm64-v17`) for live end-to-end validation, which found and fixed two deployment-only defects (see the live addendum below). B01 now rejects zero/unsupported historical intervals before arithmetic or store access. B02 adds typed source-loss/reconnect/decode signals, stale-depth gating, coalesced snapshot requests and boundary-checked recovery. B03 re-derives late windows from exact retained fills and leaves stored rows unchanged when exact inputs are unavailable. B04 advances per-interval durable cursors only after successful upserts, holds/rewinds finality while lagging, reconciles startup cursors against actual rows, and mounts a bounded 1 Gi writer-spool PVC. TDengine write acknowledgement is also tightened (MDS-SQL05): non-2xx statuses and successful responses missing `code` are rejected, so they cannot advance the durable frontier. The operator applies/prunes that PVC with a market-data-only selector so shard data PVCs cannot be selected. The B03 exact-identity and B04 readiness/finality caveats are now closed in the 2026-12-01 working tree; the remaining important/SQL findings are still open. A verifier pass over the B03/B04 work closed four follow-ups in the same tree: trade-log adjacency no longer fabricates gaps (MDS-I05), plain writer lag no longer writes durable gaps, only exact sealed-window rewrites close repairable local gaps while input-loss ranges stay open, `/history/status` reads durable open gaps even on read-only replicas, a benign `Reconnected` signal no longer poisons finality, and tap drops are attributed per symbol instead of globally. Follow-up hardening in the same tree also gives every independent source loss its own durable range (repairing the first cannot clear a later one), bounds the `bar_last_ord` cursor to TDengine `INT` (`i32::MAX`) so a blocked window at `(1,0)` cannot make `bar_state` unreadable, and makes a failed REST gap close independently retryable on the next poll (MDS-I08, partial). The 2026-12-01 #3 batch closes the remaining fence/recovery findings: MDS-I06 adds a monotonic `bar_state.fence` with pre/post upsert checks plus a one-replica `Recreate`/HPA-max-1 writer gate; MDS-I07 returns an explicit incomplete page-cap result and resumes at the first unprocessed Binance window per interval; MDS-I08 serializes REST and live read/upsert through a per-symbol lock; MDS-I19 streams spool files and repairs a torn tail on open; MDS-SQL04 allocates strictly increasing audit timestamps. Market-data 85 lib + 19 history + 19 WebSocket tests and k8s-control-plane 247 tests pass; fmt and clippy pass. The 2026-12-01 #16 pass then closed MDS-SQL01, MDS-I04 (including live `k.seq`/`k.rev`), MDS-I05 (including interval-scoped gap identity) and MDS-S06; the #5 pass closed MDS-I17 and MDS-I24 and the critical-task portion of MDS-S05. The #4 pass closed MDS-I10/I11/I14/I15 and the bounds parts of MDS-I03/I12/I26 (atomic admission, one multiplexed forwarder per connection, connection/subscription/queue/SQL limits, 4,096-client one-stream stress); the 4,096×1,024 product is intentionally rejected; #18b recorded the 4,096×4 / 16×1,024 tiers and byte budget (2026-12-09). The #6 pass closed MDS-I20/I22/SQL02/SQL07/SQL10/SQL11 and added the production knobs/fallback policy for MDS-I23 (production CRs must set the API CIDR/ports). The 2026-12-03 #19 pass closes MDS-I13 and MDS-I16 (25 important → 23 open) with the final-value flush, zero-copy raw writes, snapshot encoding outside the shared lock, and the pipelined/cached `/klines` catalog.

Severity meanings:

- **blocking** — can corrupt served/durable data or gives a remote client a direct availability attack; fix before production use.
- **important** — material production risk under a credible failure, deployment, or abuse scenario; fix or explicitly accept with an owner and test.
- **suggestion** — hardening, operability, or contract improvement; not a release blocker by itself.

“Confirmed defect” means the implementation path is directly demonstrable from code (and, where stated, runtime-probed). “Risk” means the code exposes the stated failure mode but impact depends on load, configuration, or an upstream/deployment event. “Unknown” means this audit could not validate it, not that it is safe.

---

## Verification performed

| Check | Result |
|---|---|
| `cargo test --manifest-path market_data_system/Cargo.toml --lib --tests` | Passed: 36 library + 3 binary + 1 archive + 13 WebSocket tests. The TDengine integration target reported ok but **silently skipped** because `TDENGINE_URL` is unset (`tests/history.rs:90-95`). |
| `cargo test --manifest-path market_data_system/Cargo.toml --features aeron,aeron-precompiled --test aeron` | Passed: 2 Aeron IPC/snapshot-request tests. |
| `cargo check --manifest-path market_data_system/Cargo.toml --features aeron,aeron-precompiled --lib --bins --tests` | Passed. |
| `cargo clippy --manifest-path market_data_system/Cargo.toml --lib --bins --tests -- -D warnings` | Passed. Benches were deliberately excluded because another agent owns `ws_fanout.rs`. |
| `cargo fmt --manifest-path market_data_system/Cargo.toml --all -- --check` | Passed. |
| Runtime probe: read-only history + `GET /klines?...&interval=0ms&startTime=1` | `Empty reply from server`; Actix logged `thread 'actix-server worker 1' panicked at src/server.rs:456:30: attempt to divide by zero`. The worker was replaced, so repeated requests can consume workers/log capacity without killing the whole process. |
| Runtime probe: mock TDengine `bar_state` with 2023 timestamp strings | `/bars` returned revision `42` but `X-Bar-Sealed-Through` was the current wall-clock watermark, not the mocked durable value. This confirms timestamp fields are parsed as zero. |
| `cargo audit` | Unavailable (`no such command: audit`). No dependency-advisory conclusion is claimed. |
| Separate stress report | Read after it appeared: 2,048 one-stream loopback clients completed, but with queue/broadcast capacity 4,096, reduced exact-mode offer rates, and no 4,096 × 1,024 production-cap workload. It does not invalidate the code-backed amplification/byte-budget risks. |
| `git diff --stat -- market_data_system ':!market_data_system/benches/ws_fanout.rs'` | No source diff from this audit. |

The existing suite is useful functional coverage, but it does not exercise the security limits, reconnect loss, late-data corruption, failed-write checkpointing, or deployment-policy compatibility identified below.

---

# Remediated findings (history)

The following findings are retained for audit history and regression context.
The blockers and MDS-I18/MDS-SQL05 are **fixed in commit `eedf9e1`**; MDS-I01, MDS-I02, MDS-SQL03, MDS-SQL08, MDS-SQL09, MDS-I06, MDS-I07, MDS-I08, MDS-I19 and MDS-SQL04 are **fixed in the 2026-12-01 working tree**. Normal CI tests cover every remediation. Live OrbStack validation on btcusdt exercised the `bar_state.fence` migration, stale-writer rejection, restart recovery, the one-replica `Recreate`/RWO-PVC rollout and spool replay; the REST page-cap and torn-tail paths remain unit/integration-tested.

## MDS-B01 — `interval=0ms` causes a remote divide-by-zero panic

- **Severity/category:** blocking · security/availability
- **Status:** confirmed defect; runtime reproduced.
- **Evidence:** `market_data_system/src/protocol.rs:142-163`; `market_data_system/src/server.rs:409-456`.
- **Failure/abuse scenario:** `parse_kline_interval("0ms")` returns `Some(0)`. `/klines` accepts it and constructs `align = |value| value / interval_ms * interval_ms`; supplying `startTime` or `endTime` divides by zero. An unauthenticated client admitted by the gateway can repeatedly panic Actix workers and force empty replies. The gateway's request-rate limit reduces volume but does not make the endpoint correct.
- **Current controls:** symbol validation, query deserialization, and a 1,000-row response cap do not validate a positive/supported interval. Actix replaces the panicked worker, which limits process impact but still permits worker/log exhaustion.
- **Fix:** reject zero in `parse_kline_interval`; validate the HTTP interval against the materialized/rollup-supported set before any arithmetic or store call. Audit all other user-derived divisors.
- **Regression test:** unit-test rejection of `0ms`; integration-test `/klines?...&interval=0ms&startTime=1` returns `400 -1120`, no panic, and the service remains healthy.

## MDS-B02 — Lost source frames/reconnects can leave depth and sequenced streams stale indefinitely

- **Severity/category:** blocking · correctness
- **Status:** confirmed defect by code path.
- **Evidence:** `market_data_system/src/nats_source.rs:58-138`; `market_data_system/src/feed.rs:441-491,617-632,694-719`; `market_data_system/src/source.rs:135-207`.
- **Failure scenario:** Core NATS is at-most-once. On reconnect, the source resubscribes but neither emits a loss signal nor requests a snapshot. JSONL malformed lines and Aeron decode errors are likewise surfaced only as `Err` items, which `Feed::run` logs and ignores (`feed.rs:468-471`). A missing delta/trade is not detected: `seen` only rejects duplicates. Periodic reset snapshots are explicitly ignored once `snapshot_seen && !depth_stale` (`feed.rs:626-632`), and startup snapshot retries stop after the first snapshot (`feed.rs:458-466`). The service can therefore serve a stale book, miss trades, and still report ready because later heartbeats refresh liveness.
- **Current controls:** transport reconnect/backoff, dedupe, periodic engine snapshots, and heartbeat freshness exist. None detects a hole or forces recovery after a connection loss.
- **Fix:** add explicit source-loss/reconnect notifications; track per-stream continuity/epoch where the protocol provides it; on any suspected hole mark depth stale, notify sequenced consumers, request a snapshot, and accept a forced reset even when a snapshot was previously seen. Do not use heartbeat freshness as proof of completeness.
- **Regression test:** snapshot → delta seq 11 → drop/reconnect → delta seq 13; assert a resync, fresh snapshot, and no ready/stale-book response. Add malformed-frame and Aeron/NATS reconnect variants.

## MDS-B03 — A late trade overwrites sealed history instead of revising it

- **Severity/category:** blocking · correctness/data integrity
- **Status:** confirmed defect by code path.
- **Evidence:** `market_data_system/src/history/builder.rs:57-106`; `market_data_system/src/history/runtime.rs:262-286,449-499`; `market_data_system/src/history/tdengine.rs:196-211`.
- **Failure scenario:** the builder keeps only one open window per interval. An out-of-order trade closes the current future window and starts the late window. `revise_late_row` then replaces an existing sealed row with the new builder row, which contains only the late trade, rather than merging/re-deriving the stored window. Example: trades in 10:01, then one late 10:00 trade, then another 10:01 trade cause the stored 10:01 aggregate to be replaced by only the last trade. The audit row records the bad replacement; it does not preserve the prior OHLCV/trade count.
- **Current controls:** `(log_index, ordinal)` dedupe and a `bar_revisions` audit exist, but there is no re-derivation from spool/children and no containing-window cascade. Existing builder tests use ordered trades only (`tests/history.rs:126-199`, `builder.rs:157-209`).
- **Fix:** on late data, re-derive the exact 1s window from retained trades or stored children, merge the late fill, then re-derive 1m/5m and audit before publishing. If inputs are unavailable, record a gap rather than overwrite.
- **Regression test:** ordered 10:01 aggregate → late 10:00 → next 10:01; assert both 10:01 trades remain, revision/audit is correct, and 1m/5m match a direct rollup.

## MDS-B04 — Durable history cursors can advance past rows that were not successfully written

- **Severity/category:** blocking · correctness/durability
- **Status:** confirmed defect by code path; production impact amplified by rendered storage.
- **Evidence:** `market_data_system/src/history/runtime.rs:290-368,372-410,503-533`; `market_data_system/src/history/spool.rs:96-128`; `k8s_control_plane/src/render.rs:1588-1592,1671-1681`.
- **Failure scenario:** `flush_one` removes pending rows, and on TDengine failure puts them back but returns no success/failure status. The same tick then writes `bar_state` with the newest in-memory trade cursor and watermark unconditionally. If one interval fails, or pending rows are dropped at the 10,000-row retry cap, the state cursor still claims those trades. A restart replays only spool trades after that cursor. The renderer places the default spool in an unbounded `/tmp` `emptyDir`, not a PVC, so a replacement pod has no spool and permanently skips the unwritten trades.
- **Current controls:** idempotent upserts, local spool, per-row cursors, and `history_dropped_rows` help diagnosis/recovery, but none prevents the durable cursor from outrunning successful writes. A clean same-pod restart can recover; crash/replacement with an empty spool cannot.
- **Fix:** track the minimum successfully persisted cursor per interval and publish `bar_state` only from that durable frontier; never advance it on failed/dropped rows. Persist the spool on a bounded PVC for writers, mark history unready while the durable frontier lags, and reconcile before serving final data.
- **Regression test:** mock TDengine failure for one interval while `bar_state` writes succeed; restart with an empty spool and assert no trade is skipped. Render-test that writer pods mount a size-limited spool PVC.

---

## MDS-SQL05 — A malformed successful HTTP response is accepted as a durable write acknowledgement

- **Severity/category:** important · durability/data loss
- **Status:** confirmed defect by code path; trigger depends on adapter/proxy behavior.
- **Evidence:** `RestResponse.code` has `#[serde(default)]` (`market_data_system/src/history/tdengine.rs:20-28`), so an omitted code becomes zero. `sql()` never checks HTTP status and treats any decodable body with `code == 0` as success (`tdengine.rs:56-80`). `upsert()` maps that result directly to `Ok(())` (`tdengine.rs:199-211`), after which the runtime advances the persisted cursor (`runtime.rs:1065-1109`).
- **Scenario:** a proxy/adapter returns `200 {}` or another JSON object without `code` for a lost/malformed write response. The writer acknowledges rows that may not exist and advances history checkpoints. A non-2xx response carrying `{"code":0}` is also accepted.
- **Current mitigation:** reqwest has a timeout and JSON decode errors are returned; explicit non-zero TDengine codes are rejected. Missing protocol fields and HTTP failure statuses are not.
- **Recommendation:** require the `code` field (no serde default), reject non-2xx statuses before decoding, and validate the response shape/row count where the endpoint provides it. Only then acknowledge a write.
- **Regression test:** mock `200 {}`, `200 {"desc":"..."}`, and `500 {"code":0}`; all must return an error and leave the durable cursor unchanged.


## MDS-I18 — Malformed feed frames are dropped without a gap or completeness signal

- **Severity/category:** important · correctness/observability
- **Status:** confirmed defect by code path.
- **Evidence:** `market_data_system/src/nats_source.rs:112-120`; `market_data_system/src/aeron_source.rs:345-362`; `market_data_system/src/source.rs:184-206`; `market_data_system/src/feed.rs:468-471`.
- **Failure scenario:** malformed NATS/Aeron/JSONL input is logged or emitted as `Err` and skipped. Later valid frames/heartbeats restore readiness, but the missing trade/delta is never recorded. A single corrupt frame can therefore create a permanently incomplete book or tape with no `gaps`/`resyncs` counter.
- **Current controls:** transport decoders reject malformed data rather than panicking, and logs retain local evidence. There is no structured decode-error metric or recovery action.
- **Fix:** count decode errors by source/symbol, treat depth-affecting errors as a loss signal, mark stale/resync, and expose the counter in `/metrics` and alerts.
- **Regression test:** inject malformed input between valid snapshot/delta/trade frames and assert resync plus `decode_errors`/gap metrics.

## MDS-I01 — TDengine timestamp strings decode as zero in state and gap tables

- **Severity/category:** important · correctness
- **Status:** confirmed defect; runtime reproduced.
- **Remediation (2026-12-01, working tree):** every TIMESTAMP column in bar, state and gap decoding now goes through one strict `timestamp_us` decoder that accepts exact microseconds or RFC3339/ISO-8601 with a timezone and rejects null, missing, wrong-type, floating-point, pre-epoch and timezone-less values. `bar_gaps.open` now requires a JSON boolean. Unit tests cover ISO strings, numeric values, booleans, nulls and wrong types; live TDengine 3.3.6.13 remains required.
- **Evidence:** `market_data_system/src/history/state.rs:47-92,175-198`; compare the working timestamp decoder in `market_data_system/src/history/tdengine.rs:417-465`.
- **Failure scenario:** `u64_at` only accepts JSON numbers. TDengine REST returns TIMESTAMP values as strings such as `2023-11-14T22:13:20.000000Z`. Consequently `sealed_through_us`, `first_ts_us`, gap bounds, and `noticed_us` become zero. `/bars` falls back to wall time, REST tail starts at the epoch, and `X-Bar-Open-Gaps` filtering sees `0..0`, hiding real gaps.
- **Current controls:** numeric cursor/revision fields still parse, which is why the happy-path integration test can pass. The bar-row decoder handles timestamps, but state/gap accessors do not use it.
- **Fix:** use one strict timestamp decoder for every TDengine TIMESTAMP column, or cast timestamps to an exact numeric representation in these queries. Fail the query if a required timestamp is not parseable.
- **Regression test:** mock REST rows with ISO timestamp strings; assert exact state/gap microseconds and headers. Add a real-TDengine gated case.


## MDS-I02 — Bar sealing and `/klines` finality use wall-clock time, not the event-time watermark

- **Severity/category:** important · correctness
- **Status:** confirmed defect by code path.
- **Remediation (2026-12-01, working tree):** the feed now advances a deterministic `event_watermark_ms` only for trade/depth/bar/status events, excluding idle heartbeats, reset snapshots and GAP frames. The builder seals only from that event-time watermark plus `seal_lag_ms`; `seal_due` no longer reads a clock, and `/klines`/`/bars` derive finality from the durable `bar_state.sealed_through_us` (lowered while the writer reports lag). `/history/status` and `/ready` expose the watermark, lag, blocked windows and `authoritative_finality`. Tests stop the feed and advance wall time to prove no seal, then resume with a newer event watermark and prove normal sealing.
- **Evidence:** `market_data_system/src/history/builder.rs:109-133`; `market_data_system/src/history/runtime.rs:309-318,442-447`; `market_data_system/src/server.rs:451-455,614-623`; `market_data_system/src/history/query.rs:116-133,215-219`.
- **Failure scenario:** `seal_due(now_us())` is driven by `SystemTime`, and `/klines` computes `sealed_through = now - seal_lag`. If the feed stops, wall time eventually seals open windows and `x=true` is served even though no newer replicated event proves the window complete. `/bars` attempts a durable watermark but falls back to wall time when state is absent/zero (see MDS-I01).
- **Current controls:** feed heartbeat freshness makes `/ready` false, but history queries and the writer do not gate sealing on it. The design's event-time watermark is not tapped into the history writer.
- **Fix:** feed the replicated status/watermark into the writer and readers; seal only from event time plus lag. On stale feed, keep open windows non-final and return the documented retry/conflict response.
- **Regression test:** stop the feed, advance the test clock, and assert no open window becomes sealed/final; resume with a newer watermark and assert normal sealing.


## MDS-SQL03 — 5m rollup source selection is global and fails open on query errors

- **Severity/category:** important · correctness/availability
- **Status:** confirmed defect by code path.
- **Remediation (2026-12-01, working tree):** `has_bars` is now `io::Result<bool>`; range-local `has_bars_in_range` and `latest_bar_in_range` drive `query::rollup_source_for_range`, and `/klines`/`/bars` propagate probe failures as `503`. A 5m source is selected only when it has rows in the requested range and its newest `seq` is not behind the 1m frontier. Tests inject probe errors and assert `503` with no silent fallback.
- **Evidence:** `market_data_system/src/history/tdengine.rs:229-238` returns `false` both for an empty table and for every error. `/klines` uses that table-global boolean at `market_data_system/src/server.rs:450-462`; `/bars` selects 5m without any availability check at `server.rs:694-698`.
- **Scenario:** a partially migrated store has an old 5m row but recent data only in 1m. A recent 30m request chooses 5m, receives no relevant children, and densification fabricates flat bars despite valid 1m data. Separately, a timeout/permission/corruption error on the 5m probe is treated as “empty,” silently downgrading to 1m instead of returning `503`.
- **Current mitigation:** `/klines` falls back when the whole 5m subtable is empty, and 1m is normally materialized. Neither handles range coverage nor distinguishes an error from emptiness; `/bars` lacks even the global fallback (also noted under MDS-S06).
- **Recommendation:** make the probe return a tri-state `Result<bool>`, propagate errors, and choose the source per requested range/coverage. If neither source covers the range, return a typed incomplete-history response rather than synthesizing over known missing children.
- **Regression test:** seed only old 5m data plus recent 1m data and query the recent range; inject a 5m probe error and assert `503` with no silent 1m answer.


## MDS-SQL08 — Expired history is served as plausible synthetic bars instead of `410`

- **Severity/category:** important · correctness/API contract
- **Status:** confirmed defect by code path.
- **Remediation (2026-12-01, working tree):** `HistoryStore::verified_retention` reads `information_schema.ins_databases.keep`, accepts only a positive day count or three identical tiers, and fails closed on malformed or missing metadata. `/klines` and `/bars` return `410` with `X-Bar-Retention-Days` for wholly expired ranges, while ranges ending at or before `bar_state.first_ts` keep the documented pre-listing empty response. Tests cover expired versus pre-listing ranges and malformed KEEP rows.
- **Evidence:** `keep_days` is used only in `CREATE DATABASE` (`market_data_system/src/history/tdengine.rs:97-103`). The `/klines` range/query/response path (`server.rs:470-555`) and `/bars` path (`server.rs:700-788`) never compare the request with a retention boundary, despite the documented `410` contract at `docs/HISTORICAL_BARS.md:1326-1328`.
- **Scenario:** a request older than KEEP finds no stored rows. With no earlier close, densification emits zero-priced flat bars (or carries an available prior close forward), making expired data look like a legitimate no-trade period. `/bars` cannot distinguish pre-listing emptiness from data that aged out.
- **Current mitigation:** TDengine enforces KEEP, and `bar_state.first_ts` exists, but the query path does not use either to classify the range. MDS-I01 can also make `first_ts` zero.
- **Recommendation:** verify the database KEEP at startup, compute the exact oldest retained boundary, and return `410` with `X-Bar-Retention-Days` for ranges wholly outside it. Use a trustworthy `first_ts` to distinguish pre-listing ranges. Define boundary behavior for ranges that straddle retention.
- **Regression test:** configure a short KEEP or mock verified retention metadata; query before the boundary and assert `410`, while a pre-listing range still returns the documented empty result.


## MDS-SQL09 — The documented pre-write DECIMAL range guard does not exist

- **Severity/category:** important · correctness/availability
- **Status:** confirmed defect by code path.
- **Remediation (2026-12-01, working tree):** `decimal::validate_bar` checks all eight `DECIMAL(38,18)` fields plus TIMESTAMP/BIGINT/INT storage bounds before SQL construction and returns a typed row/field error. `HistoryStore::upsert` validates first, `upsert_valid_rows` filters siblings, and `flush_one` quarantines a poison row with a gap and `bar_decimal_rejected_total` while persisting valid rows. Tests cover exact positive/negative boundaries, 21-integer-digit overflow and sibling persistence.
- **Evidence:** `decimal::to_sql` formats any `Fixed` without checking the `DECIMAL(38,18)` bound (`market_data_system/src/history/decimal.rs:20-27`). The bound check exists only in the read/REST parser (`decimal.rs:66-72`). `row_values` emits every value directly (`tdengine.rs:358-390`) and `upsert` performs no validation (`tdengine.rs:199-211`), contrary to `docs/HISTORICAL_BARS.md:1129-1132`.
- **Scenario:** a malformed feed/import or cumulative volume above `10^20` creates one poison row. TDengine rejects the statement; the runtime requeues it and retries (`runtime.rs:1065-1098`), so the poison row can repeatedly fail its interval batch and block later valid history. No `bar_decimal_rejected_total` is incremented.
- **Current mitigation:** TDengine returns a decimal-overflow error rather than silently rounding, retries are logged, and the pending map is capped. Those controls bound damage but do not isolate the bad row or implement the promised guard.
- **Recommendation:** validate every row before SQL construction, quarantine/reject the offending row with a gap and metric, and never include it in a batch with valid rows. Test the exact positive/negative `DECIMAL(38,18)` boundaries and aggregate overflow.
- **Regression test:** inject a 21-integer-digit price and an overflowing cumulative volume; assert a controlled row-level rejection/metric and that subsequent valid rows still persist.


# Important findings

## MDS-I03 — `/bars` permits unbounded TDengine work and response amplification

- **Severity/category:** important · security/performance
- **Status:** remediated in the 2026-12-01 working tree.
- **Evidence:** `market_data_system/src/server.rs` (`bars`, `open_gaps`, history query semaphore); `market_data_system/src/history/state.rs` (`load_gaps_overlapping`); `market_data_system/src/history/tdengine.rs` (`sql`, `MAX_SQL_RESPONSE_BYTES`); `market_data_system/src/history/runtime.rs` (chunked flush).
- **Failure scenario:** unlike `/klines`, `/bars` does not clamp an explicit time range to `limit × interval`. A request with a tiny `limit` and a huge `startTimeUs..endTimeUs` makes TDengine materialize the whole retained range before Rust truncates it. Every `/bars` request also reads the entire append-only `bar_gaps` table. There is no 1 MiB response cap or 1 s query timeout; `reqwest` allows 10 s and unbounded response bodies. One admitted request can consume substantial DB, heap, and worker capacity.
- **Remediation (2026-12-01):** an explicit `/bars` range is clamped to `limit` windows before SQL; gap reads use `WHERE gap_end > start AND gap_start < end`; every TDengine REST response is capped at 32 MiB before JSON decoding; `/klines` and `/bars` admit at most `--max-history-queries` (default 64) concurrent TDengine queries and return `429`/`Retry-After` above that; history flushes are `batch_rows`-chunked.
- **Remaining:** the TDengine HTTP timeout remains 10 s; a shorter per-query timeout can be tuned with the deployment.
- **Regression test:** `native_ranges_align_to_windows_and_honour_include_open`, the gated TDengine tests, and the query-budget field in `Config`.

## MDS-I04 — The WebSocket/history repair protocol lacks `seq`/`rev`, and the repair floor is never advanced

- **Severity/category:** important · correctness/API contract
- **Status:** remediated in the 2026-12-01 working tree.
- **Evidence:** `market_data_system/src/protocol.rs:408-437`; `market_data_system/src/history/tdengine.rs` (`repair_floor_seq`, `bars_since`); `market_data_system/src/history/runtime.rs` (`repair_floor_seq`/`repair_floor_at_us` cache and checkpoint); `market_data_system/src/server.rs` (`since <= floor` → `410`).
- **Failure scenario:** live and replayed kline payloads omit `k.seq` and `k.rev`, although `BarRecord`/`BarRow` carry them and the documented repair protocol requires them. A client cannot reliably detect missed kline updates or call `/bars?since=<last_seq>`. In addition, every `bar_state` write hardcoded `repair_floor_seq = 0`, so only `since=0` is rejected; arbitrarily old cursors received a partial recent slice instead of `410`.
- **Remediation:** the writer computes, at most once a minute, the maximum `seq` over 1s/1m/5m
  windows whose window ends at or before `sealed_through - --repair-window-secs`; a coarse window
  that overlaps the slice is excluded from the floor and included by `bars_since`, so a repair can
  still see changes inside the slice. The floor is monotonic across refreshes and is persisted with
  the existing `bar_state` checkpoint, so a read-only service sees the writer's value.
  `/bars?since=` returns `410` with `X-Bar-Oldest-Seq = floor + 1` for any cursor at or below it.
- **Remaining:** none for the repair contract. The per-subscribe `klineSnapshot` envelope remains an
  optional client optimization; the implemented replay sends ordinary `e=kline` frames with the
  same additive provenance so Binance-shaped clients are unaffected.
- **Regression test:** `repair_cursor_at_or_below_the_published_floor_fails_closed` covers the
  `410`/header boundary; `writer_publishes_a_repair_floor_for_windows_outside_the_slice` covers the
  writer checkpoint and the coarse-window overlap rule; `repair_floor_uses_the_highest_sequence_older_than_the_slice`
  covers the SQL floor; `kline_payload_keeps_the_reference_shape_and_adds_provenance` and
  `kline_subscribe_replays_retained_bars` cover live/replayed `k.seq`/`k.rev`.

## MDS-I05 — Gap detection creates false gaps, while known gaps are not fail-closed

- **Severity/category:** important · correctness/observability
- **Status:** remediated in the 2026-12-01 working tree.
- **Evidence:** `market_data_system/src/history/runtime.rs:700-740,1120-1220`; `market_data_system/src/server.rs` (`open_gaps`, `gap_conflict`); `market_data_system/src/history/state.rs` (`append_gap`, `load_gaps`); `market_data_system/src/history/tdengine.rs` (`bar_gaps` schema).
- **Failure scenario:** the writer treats a jump between consecutive **trade** log positions as lost frames. Non-trade Raft entries legitimately sit between trades, so ordinary order/cancel/config activity records false open gaps. Conversely, `/klines` never checks `bar_gaps`, and `/bars` only adds a best-effort header that clients may ignore; synthetic flat bars can be served across known missing ranges. MDS-I01 also makes real gap bounds disappear.
- **Current controls:** `history_gaps_detected` and `X-Bar-Open-Gaps` provide diagnostics; the native `/bars` API refuses an overlapping range, and `/klines` keeps the dense reference array with the same header.
- **Remediation (2026-12-01, working tree):** trade-log adjacency no longer records a gap; only the engine GAP frame, a typed source-loss/decode signal, or a dropped history-tap event can mark inputs incomplete. A plain writer lag (pending rows or a retryable flush failure) holds finality but writes no durable gap. Loss ranges are deliberately never exactly one materialized window wide, so the writer closes only exact **sealed-window** rewrites (late-window and poison repairs, including gaps loaded at startup) and leaves input-loss ranges open until an exact repair closes them. Startup loads every open gap; `/history/status` re-reads the durable gap table even on a read-only replica and returns `503` on a read failure; `input_incomplete`, `open_gap_count` and up to 16 `open_gaps` are exposed, and any open gap holds `authoritative_finality`. A benign `Reconnected` signal no longer marks history incomplete, and tap drops are counted per symbol so one symbol cannot poison another's finality. `bar_gaps` now carries `i` (materialized interval, NULL = all), `reason` and `detail`; the upgrade is an idempotent `ALTER STABLE`, legacy rows decode as feed-wide, and a newer reader falls back to the four-column shape if the writer has not migrated yet. Native `/bars` (including `since`) returns `409` with the overlapping bounds in `X-Bar-Open-Gaps`; `/klines` serves the dense Binance array and adds the same header. A purely pre-listing empty range still returns `[]`. Regression tests cover log 1→5 with non-trade entries, a real GAP signal, a single-window gap closing across restart, an unrelated multi-window gap surviving a full replay, read-only durable-gap status, benign reconnect, per-symbol drop attribution, interval-scoped reads, the legacy fallback and a live TDengine schema migration.
- **Remaining:** the archive importer/reconciler and interval-scoped REST-tail completeness remain deferred; the REST tail closes its own bracket per interval.
- **Regression test:** `binance_klines_surface_gaps_while_native_bars_fail_closed`, `interval_scoped_gaps_only_block_their_own_series`, `legacy_gap_rows_fall_back_and_decode_as_feed_wide` and `tdengine_upgrades_a_legacy_gap_stable` cover the contract, scope and migration.

## MDS-I06 — Lease coordination is advisory but the stale writer can still overwrite newer state

- **Severity/category:** important · correctness/concurrency
- **Status:** remediated in the 2026-12-01 working tree.
- **Evidence:** `market_data_system/src/history/lease.rs:121-142,284-332,395-429`; `market_data_system/src/history/runtime.rs:224-331,372-410`; `market_data_system/src/history/tdengine.rs:196-211`; `k8s_control_plane/src/model.rs:1081-1092`; `k8s_control_plane/src/render.rs:1785-1827`.
- **Failure scenario:** the ownership flag is checked before an awaited upsert, with no fencing token or compare-and-set at TDengine. A partitioned old writer can complete an in-flight write after a replacement takes the Lease. While not owner, the old writer still advances in-memory cursors/builders and retains `pending`; if it reacquires, it can flush stale aggregates over newer rows. Clock skew can also make `can_take_over` expire a live holder early. Writer services are not prevented from scaling above one replica.
- **Current controls:** resourceVersion protects the Lease object, and flags gate most flushes/state writes. They do not fence DB writes, clear stale pending state, or enforce a single writer replica.
- **Remediation (2026-12-01):** `bar_state` gained a monotonic `fence BIGINT`; startup allocates `max(fence)+1` and every bar upsert calls `upsert_fenced`, checking the durable fence before and after the INSERT. A stale writer gets `PermissionDenied`, clears pending/blocked work, holds finality and requires a restart to rebuild from durable rows. Writable history is rendered as one replica with `strategy: Recreate` and an HPA capped at one. The fence is a pre/post storage guard, not an atomic compare-and-set; the one-replica gate bounds the race window.
- **Fix:** add a monotonically increasing fencing epoch and reject stale writes at the storage boundary (or serialize through a single fenced writer); on lease loss stop/rebuild builder state from durable rows; clear pending work; force writer HPA/Deployment max replicas to one until fencing exists.
- **Regression test:** `stale_writer_fence_is_rejected` and `stale_writer_fence_is_rejected_before_the_insert` cover the durable-fence comparison; `fencing_clears_pending_and_holds_finality` covers the writer-state cleanup. A live higher-fence rejection and restart recovery were validated on btcusdt; a true concurrent two-writer split-brain remains a lab acceptance item.

## MDS-I07 — REST tail advances its high-water mark after hitting the page cap

- **Severity/category:** important · correctness
- **Status:** remediated in the 2026-12-01 working tree.
- **Evidence:** `market_data_system/src/history/rest.rs:48-49,257-319,348-429`.
- **Failure scenario:** `backfill` stops after `MAX_PAGES_PER_POLL = 64` but reports only the number written, not whether it reached `to_ms`. If the upstream budget still has tokens, `spawn` treats the poll as complete and advances `last_end` to `to_us`. A long outage/first backfill can therefore skip the unprocessed tail permanently. With MDS-I01, the initial range can begin at the epoch, making this especially easy to hit.
- **Current controls:** request-weight budgeting and retrying while throttled/failed help, but a successful truncated page loop is indistinguishable from completion.
- **Remediation (2026-12-01):** `backfill` returns `BackfillOutcome { written, complete, resume_from_us }`. The loop follows Binance `/api/v3/klines` semantics: `endTime` is inclusive, a full page continues at `last open + interval`, and a short page completes the range. A page-cap stop returns the first unprocessed window, and `spawn` tracks a separate cursor per `(symbol, interval)` and advances only over the contiguous processed prefix.
- **Fix:** return an explicit `complete/reached_end` result and advance the cursor only to the last contiguous processed boundary. Persist the cursor or recompute from durable state after restart.
- **Regression test:** `page_cap_reports_the_first_unprocessed_window` mocks two pages per poll and asserts the second poll resumes at the first unprocessed Binance window rather than jumping to `to_us`.

## MDS-I08 — REST backfill can overwrite a concurrently written live row and can leave gaps open forever

- **Severity/category:** important · correctness/concurrency
- **Status:** remediated in the 2026-12-01 working tree.
- **Evidence:** `market_data_system/src/history/rest.rs:257-470`; `market_data_system/src/history/runtime.rs:266-287,503-559`.
- **Failure scenario:** REST checks existing rows and later upserts missing rows while the live writer runs independently. A live row inserted between the check and REST upsert is overwritten without a revision. Separately, if the closing `append_gap(..., false)` fails after a successful REST upsert, the next poll sees the row as already known, skips `persist_group`, and never retries the close.
- **Current controls:** Lease ownership is shared by both tasks but does not serialize them; the comment “live rows are never replaced” is not enforced atomically. Audit rows are not written for REST/live conflicts.
- **Remediation (2026-12-01):** the live writer and REST tail share a per-symbol `MergeLocks` mutex across the complete “read existing rows → filter missing → upsert → close gap” sequence. REST cannot observe an absent row, pause, and then overwrite a live insert; the live flush waits for the same lock. The failed-close retry remains in place, and both paths write through `upsert_fenced`.
- **Fix (applied):** merge under a per-symbol writer lock or use conditional/fenced storage operations; compare source/cursor before overwrite and route differences through revision auditing.
- **Regression test:** `rest_waits_for_the_symbol_merge_lock_before_touching_the_store` holds the shared lock and asserts REST issues no store read/write until it is released; `failed_gap_close_is_retried_on_the_next_poll` covers the close retry.

## MDS-I09 — The service boundary has no Origin/Host/per-IP policy, and the Ingress is catch-all

- **Severity/category:** important · security
- **Status:** risk with confirmed missing controls; gateway behavior is an unknown outside this repository.
- **Evidence:** `market_data_system/src/server.rs:216-232,782-859`; `k8s_control_plane/src/render.rs:1730-1765,1839-1847`.
- **Failure scenario:** Actix validates the WebSocket upgrade headers but the service never validates `Origin` or an allowed `Host`, and has no per-IP quotas/authentication. A malicious web origin can open sockets to a reachable internal endpoint (WebSockets are not protected by CORS) and consume connection/subscription/snapshot capacity or read feed data if gateway cookie auth is used. The rendered Ingress routes `/` to the service, so `/metrics`, `/info`, `/klines`, and `/bars` are exposed unless the gateway separately allow-lists/authenticates each route.
- **Current controls:** private ClusterIP, gateway/observability/control-plane namespace ingress, gateway-owned TLS/auth/rate limits, and read-only market data reduce impact. They do not protect against cross-origin socket use, compromised allowed pods, gateway misrouting, or resource exhaustion at the service. There is no destructive order-entry route.
- **Fix:** codify the gateway contract with an Origin/Host allowlist at the service (or a mandatory authenticated proxy mode), per-IP connection/control quotas, route allow-listing, and separate public vs observability exposure. Reject unexpected Host values to reduce DNS-rebinding/internal-origin abuse.
- **Regression test:** disallowed Origin/Host handshakes fail before allocating a session; allowed gateway origins succeed; per-IP attempt limits return a typed rejection and increment metrics.

## MDS-I10 — Connection admission is a check-then-increment race

- **Severity/category:** important · security/performance
- **Status:** remediated in the 2026-12-01 working tree.
- **Evidence:** `market_data_system/src/session.rs` (`ConnectionGuard::try_acquire`); `market_data_system/src/server.rs` (`connect`).
- **Failure scenario:** multiple Actix workers can all observe `connections < max_connections`, complete handshakes, and increment afterwards. A concurrent connect burst exceeds the configured cap and its memory/task budget. Rejected attempts also have no counter.
- **Remediation (2026-12-01):** `ConnectionGuard::try_acquire` reserves a slot with a compare-and-swap before `actix_ws::handle`; the RAII guard releases it on handshake failure, normal close or panic. Rejections increment global/profile counters. `test_connection_slots_are_atomic_at_the_last_slot` synchronizes 32 threads at four slots and asserts exactly four permits.
- **Fix:** reserve a permit with `fetch_update`/compare-and-swap or a semaphore before handshake, with an RAII permit released on every error/exit. Track accepted/rejected handshakes separately.
- **Regression test:** `connection_slots_are_atomic_at_the_last_slot`.

## MDS-I11 — A slow reader can pin a session forever; latest-value queue overflow does not close it

- **Severity/category:** important · security/performance/correctness
- **Status:** remediated in the 2026-12-01 working tree.
- **Evidence:** `market_data_system/src/session.rs` (`run`, `forward`, `send_close`, `QueueBudget`); `market_data_system/src/config.rs` (`write_timeout`, byte limits).
- **Failure scenario:** `session.text(...).await` and `session.ping(...).await` send into Actix's bounded channel and can wait indefinitely on a client that stops reading. While suspended, the session cannot process pong timeout, 24-hour rotation, stop, or close. In addition, the latest-value `try_send` failure path returns without enqueueing `Close(1013)`, unlike the sequenced-lag path; the session remains open with all forwarders gone.
- **Remediation (2026-12-01):** every `session.text`, `ping`, `pong` and final `close` is wrapped in `--write-timeout-secs` (default 10 s); a timeout sets `1013` and exits, so the lifetime/pong/stop timers are no longer blocked by a slow reader. Queue-count and queued-byte overflow wait (bounded) for a slot to enqueue `Outbound::Close(1013)`, then release the receiver through `SubscriptionGuard`. The per-connection byte budget is checked before enqueueing.
- **Regression test:** `queue_budget_counts_bytes_per_connection_and_globally`, `the_inbound_limiter_counts_every_frame`, and the existing slow-consumer/conflation tests.

## MDS-I12 — Per-subscription tasks and registry keys permit global amplification

- **Severity/category:** important · security/performance
- **Status:** remediated in the 2026-12-01 working tree (capacity proof remains #18).
- **Evidence:** `market_data_system/src/session.rs` (`subscriptions`, `forward_mux`, `SubscriptionGuard`); `market_data_system/src/feed.rs` (`Registry::try_subscribe`); `market_data_system/src/protocol.rs` (`parse_stream`); `market_data_system/src/config.rs` (`max_subscriptions`).
- **Failure scenario:** every `(connection, stream)` spawns a Tokio task and broadcast receiver; there is no global subscription/task cap. At 4,096 connections × 1,024 streams this is millions of receivers/tasks. `parse_stream` also accepts arbitrary `kline_<ms>` intervals, including unconfigured ones, so clients can create many distinct registry keys and churn them even with a small symbol catalogue.
- **Remediation (2026-12-01):** one multiplexed `StreamMap` forward task now serves every subscription on a connection, so tasks are bounded by connections rather than `(connection, stream)`. The registry enforces a process-wide receiver budget (`--max-subscriptions`, default 16,384); over-budget control requests get error code 2 and initial subscriptions close with policy, with rollback of keys added by the failed request. Kline subscriptions are restricted to configured `bar_intervals_ms`. Per-connection stream caps remain.
- **Remaining:** the 4,096 × 1,024 receiver combination is intentionally rejected by the global budget; capacity evidence for realistic stream counts is in #18; #18b recorded the 4,096×4 / 16×1,024 tiers and frame-byte budget (2026-12-09).
- **Regression test:** `global_subscription_budget_rejects_across_connections`, `registry_enforces_one_global_receiver_budget` and the 4,096-client fan-out run.

## MDS-I13 — Terminal conflation/budget can discard the final update with no delayed flush

- **Severity/category:** important · correctness
- **Status:** remediated in the 2026-12-03 working tree.
- **Evidence:** `market_data_system/src/session.rs` (`SubMeta`, `forward_mux`); `market_data_system/tests/ws.rs`.
- **Failure scenario:** after draining to the newest value, the forwarder dropped it if the 100 ms window or per-second budget had not elapsed, then waited for another broadcast. If the market went quiet, that newest BBO/partial-depth value was never sent. The terminal could remain stale indefinitely until another update arrived.
- **Remediation (2026-12-03):** each latest-value subscription keeps one pending `Bytes` value with a deadline. Conflation and the shared frame budget hold the newest payload instead of dropping it; `forward_mux` selects on the earliest deadline and flushes it at the conflation deadline or the next budget refill. A newer frame replaces the payload but keeps the earliest deadline, and a monotonic pending sequence makes the oldest waiting stream win a refilled budget.
- **Regression test:** `terminal_conflates_latest_value_streams_but_fast_does_not` now asserts that a quick second BBO arrives after the 1 s window with no further feed traffic, and `terminal_frame_budget_flushes_the_newest_pending_value` repeats it at a one-frame-per-second budget boundary.

## MDS-I14 — WebSocket control handling is incomplete and only text frames are rate-limited

- **Severity/category:** important · protocol correctness/security
- **Status:** remediated in the 2026-12-01 working tree.
- **Evidence:** `market_data_system/src/session.rs` (`run`, `RateLimiter`); `market_data_system/src/config.rs` (`write_timeout`).
- **Failure scenario:** client `Ping` frames fall into `Some(Ok(_))` and receive no `Pong`, violating RFC 6455 and potentially breaking proxies/clients. Fragmented text arrives as `Continuation` and is silently ignored rather than aggregated or rejected. Binary frames and Ping/Pong/Continuation traffic bypass the 5/s limiter, enabling control-frame CPU/network churn.
- **Remediation (2026-12-01):** client `Ping` is answered with `Pong` under the write timeout; binary and continuation frames close with `1003`; every inbound frame (text, ping, pong, binary, continuation) passes the 5/s limiter. Repeated over-limit frames send the existing `code: 3` error and close with policy after five violations.
- **Regression test:** `ping_is_answered_and_binary_frames_are_rejected` and `the_inbound_limiter_counts_every_frame`.

## MDS-I15 — NATS snapshot requests use an unbounded queue with no debounce

- **Severity/category:** important · security/performance
- **Status:** remediated in the 2026-12-01 working tree.
- **Evidence:** `market_data_system/src/source.rs` (`SnapshotRequester`, `SNAPSHOT_QUEUE_CAPACITY`, `SNAPSHOT_REQUEST_DEBOUNCE`); `market_data_system/src/nats_source.rs`; `market_data_system/src/session.rs`.
- **Failure scenario:** every depth/BBO subscription on an empty/stale cache calls `request`. The NATS `UnboundedSender::send` effectively always succeeds while the receiver exists. If NATS publishing is slow or reconnecting, repeated subscribe/unsubscribe churn across many connections grows memory without bound and can storm the engine once connectivity returns.
- **Remediation (2026-12-01):** the async NATS snapshot queue is bounded at 64 and uses `try_send`; client-triggered requests go through a shared per-symbol 1 s debounce (`request_coalesced`), while startup/recovery requests bypass it so repair is not delayed. Aeron's queue was already bounded. A full queue returns false and is counted by the caller.
- **Regression test:** `client_snapshot_requests_are_coalesced_and_bounded`.

## MDS-I16 — Fan-out hot paths copy payloads per client and serialize snapshots under the shared state lock

- **Severity/category:** important · performance/concurrency
- **Status:** remediated in the 2026-12-03 working tree (write copy, snapshot lock hold, and
  catalog probes); combined mode still needs one contiguous envelope per subscriber.
- **Evidence:** `market_data_system/src/session.rs` (`run`, `snapshot_input`, `render_snapshot`,
  `forward_mux`); `market_data_system/src/server.rs` (`global_rollup_source`, `retention_gone`);
  `market_data_system/src/history/catalog.rs`.
- **Failure scenario:** the writer converted every shared `Bytes` frame to a fresh `Vec`/`String`,
  negating serialize-once sharing for raw sockets. Subscribe-time depth snapshots and up to 1,000
  klines were JSON-encoded while holding `SharedState`, blocking the feed and all other subscribers
  for that symbol. Combined-stream wrapping added another per-client allocation. Large snapshots
  therefore amplified CPU, memory, and lock contention across clients.
- **Remediation (2026-12-03):** the writer builds `bytestring::ByteString` directly from the shared
  `Bytes` (no `to_vec`/`String` copy). Subscribe-time snapshots clone only the selected depth/BBO/
  kline inputs under `SharedState` and JSON-encode in `render_snapshot` after the lock is released.
  A combined text frame still needs one contiguous per-subscriber envelope for WebSocket framing,
  but it no longer pays a second write copy. Held latest values reserve their bytes against the
  connection queue budget and the deferred counters are documented as deferrals, not drops. An
  unsubscribe drops the receiver and held value before its control ack. `/klines` now pipelines
  independent TDengine probes (state + source selection, gaps + range source + retention, page +
  previous close) and reuses a short-lived `HistoryCatalog` snapshot for retention (60 s) and
  newest-bar source selection (500 ms; empty miss 50 ms); a per-key lock coalesces source-probe
  misses and the retention cache lock single-flights a cold KEEP probe. The page/previous-close
  join cancels a failed sibling. Default-range `last_ts` is not cached, so a fresh bar is never
  hidden by a warm source probe.
- **Regression test:** `concurrent_subscribes_keep_the_depth_boundary_during_feed_updates` runs
  eight subscribers against a live delta stream and asserts every first advancing diff starts at
  or before `snapshot.lastUpdateId + 1`; the snapshot and kline replay tests keep payload parity.

## MDS-I17 — Feed identity and stream/body consistency are not validated

- **Severity/category:** important · correctness/trust boundary
- **Status:** remediated in the 2026-12-01 working tree.
- **Evidence:** `market_data_system/src/server.rs` (`validate_feed_sources`, `/ready`); `market_data_system/src/feed.rs` (`apply`, `expected_stream`, `quarantine`); `market_data_system/src/nats_source.rs` (`decode_nats_frame`); `market_data_system/src/main.rs` (`normalize_nats_prefix`).
- **Failure scenario:** the feed labels every decoded body with the configured `SymbolSpec` without checking `MarketMessage.symbol_id`, and NATS checks only that the subject suffix is in the numeric stream range, not that it equals the decoded `message.stream`. A wrong `--symbol` id, duplicated symbol id, bad JSONL file, or contaminated NATS subject can silently publish another instrument's data under the configured symbol. `/ready` can still become true.
- **Current controls:** CLI symbol-name validation, per-source configuration, and wire decoding exist; startup and per-frame checks now prove semantic identity.
- **Remediation (2026-12-01):** `start` rejects duplicate configured symbol ids, duplicate/mismatched sources and missing/extra sources before spawning anything. `main` rejects duplicate `--symbol` ids and normalizes/validates NATS subject prefixes (no empty tokens, wildcards, whitespace or unsafe characters). Every decoded frame is checked before dedupe: its `symbol_id` must be this feed's id or another *configured* symbol sharing the multicast transport (ignored and counted as `feed_foreign_frames`). An unconfigured id increments `feed_identity_rejections`; a stream/body mismatch increments `feed_stream_mismatches`; both set a sticky `SharedState.semantic_error`, hold history finality, stale depth and make `/ready` fail. NATS additionally rejects a subject stream that disagrees with the decoded body and a `symbol_id` that differs from the source's configured id as `SourceErrorKind::Semantic`; the subject comparison maps the canonical wire stream through `stream_base` (a base-2011 feed uses subject 2016 for canonical status 2006).
- **Regression test:** `unconfigured_symbol_id_quarantines_the_feed`, `stream_body_mismatch_quarantines_the_feed`, `frames_for_another_configured_symbol_are_ignored`, `startup_rejects_duplicate_symbol_ids_and_mismatched_sources`, `subject_and_symbol_mismatches_are_semantic_errors` and `nats_subject_prefixes_reject_wildcards_and_ambiguous_tokens`.

## MDS-I19 — Spool recovery is fragile and the rendered writer spool is ephemeral/unbounded

- **Severity/category:** important · correctness/performance/deployment
- **Status:** remediated in the 2026-12-01 working tree.
- **Evidence:** `market_data_system/src/history/spool.rs:96-129,131-163,176-199`; `market_data_system/src/history/runtime.rs:176-201`; `k8s_control_plane/src/render.rs:1588-1592,1671-1681`; `market_data_system/src/config.rs:115-118`.
- **Failure scenario:** replay reads each whole file with `read_to_string` and collects all retained trades into a `Vec`, so seven days of high-volume trades can exhaust memory/startup time. A torn final JSON line makes startup fail indefinitely; there is no valid-prefix truncation. Append/sync errors are only logged, not surfaced as a health/metric failure. The default `/tmp` `emptyDir` has no size limit or PVC, allowing node disk pressure and losing same-pod recovery on replacement.
- **Current controls:** a blocking actor keeps file I/O off Tokio workers, fsync runs on a cadence, retention pruning exists, and TDengine remains the system of record. These do not provide torn-tail recovery, bounded replay, or durable writer-local storage.
- **Remediation (2026-12-01):** replay streams each day file with `BufReader` instead of `read_to_string`, so memory is bounded by one line. `TradeSpool::open` repairs each writer file's tail before the actor starts: a complete JSON line missing only its newline is terminated, a partial record is truncated to the previous newline, and replay defensively skips a torn final line. The 1 Gi `ReadWriteOnce` spool PVC is retained for the one-replica writer.
- **Fix:** stream replay with byte/row limits, validate/truncate a torn tail, persist a checksum/commit marker, expose spool errors/lag, mount a size-limited PVC for writers, and alert before disk saturation.
- **Regression test:** `spool_repairs_a_torn_tail_on_open`, `spool_replay_ignores_a_torn_tail_without_startup_repair` and `spool_repair_keeps_a_complete_unterminated_record` cover the valid-prefix and repaired-tail paths; the PVC render test remains.

## MDS-I20 — `--tdengine-auto-create=false` still performs DDL and metadata writes

- **Severity/category:** important · correctness/least privilege
- **Status:** remediated in the 2026-12-01 working tree.
- **Evidence:** `market_data_system/src/history/tdengine.rs` (`ensure_schema`, `verify_schema`, `verify_table`); `market_data_system/src/server.rs` (read-only verification); `market_data_system/tests/history.rs` (`auto_create_false_verifies_without_ddl_or_metadata_writes`).
- **Failure scenario:** the flag is documented as “verify an operator-managed schema,” but `ensure_schema` skips only `CREATE DATABASE`; it still executes `CREATE STABLE`, `CREATE TABLE`, and `INSERT INTO bar_meta`. A production writer using a DDL-less account fails startup, and schema drift is not actually verified.
- **Remediation (2026-12-01):** `auto_create=false` calls `verify_schema` and issues no CREATE/ALTER/INSERT. Verification checks database precision, KEEP, replica, vgroups and cache model; required columns/tags on the three bar stables, state/gap/revision/import stables and each symbol child table; and `bar_meta.schema_version`. Read-only services run the same verification at startup. `auto_create=true` still creates/migrates, then verifies the result.
- **Regression test:** `auto_create_false_verifies_without_ddl_or_metadata_writes` captures SQL and rejects any DDL/DML; the gated `tdengine_verifies_an_operator_managed_schema_without_writes` runs it against the lab schema.

## MDS-I21 — TDengine credentials/TLS are not wired through the production renderer

- **Severity/category:** important · security/deployment
- **Status:** confirmed missing capability; production exposure depends on DSN/network.
- **Evidence:** `market_data_system/src/main.rs:145-153`; `market_data_system/src/config.rs:99-111`; `k8s_control_plane/src/model.rs:996-1014`; `k8s_control_plane/src/render.rs:1521-1533`; `k8s_control_plane/deploy/tdengine-ha.yaml:8-14`.
- **Failure scenario:** the service defaults to `root`/`taosdata`, and the CRD has no user/password Secret reference. The renderer emits only URL/database/lag, so a production deployment using a Secret-backed TDengine account cannot pass it to the service and may fall back to plaintext HTTP/default credentials. The HA manifest even documents credentials in `spec.history`, but that field does not exist.
- **Current controls:** the lab is explicitly plaintext/default-credentialed, and the production profile documents TLS as a prerequisite. The implementation does not enforce or wire those prerequisites.
- **Fix:** add Secret-backed TDengine credentials, mount them as env/files, redact DSNs, require verified TLS in production profiles, and use a least-privilege database role.
- **Regression test:** render a writer/reader with `secretKeyRef`; assert no secret value appears in CR/ConfigMap/args/logs and HTTP Basic uses the mounted value. Reject plaintext production DSNs.

## MDS-I22 — Production TDengine NetworkPolicy does not select rendered market-data pods

- **Severity/category:** important · deployment correctness/security
- **Status:** remediated in the 2026-12-01 working tree.
- **Evidence:** `k8s_control_plane/src/render.rs` (`market_data_labels`, TDengine egress); `k8s_control_plane/deploy/tdengine-ha.yaml`; `k8s_control_plane/src/render.rs` history test.
- **Failure scenario:** the ingress policy admits pods labeled `matching.io/role: market-data`, which the market-data renderer did not set. In the other direction, the rendered egress rule admitted only `app: tdengine` while the HA StatefulSet pods carry `app.kubernetes.io/name: tdengine-ha`/`matching.io/role: market-data-history`. Under default-deny/enforcing NetworkPolicy, production market-data pods cannot reach TDengine on 6041/6030, so history reads/writes fail despite correct application code.
- **Remediation (2026-12-01):** history-enabled market-data pods now receive `matching.io/role: market-data`, satisfying the TDengine HA ingress selector, and the egress rule admits both the lab `app: tdengine` pods and the HA `matching.io/role: market-data-history` pods. Services without history get neither the label nor database access.
- **Regression test:** `history_service_renders_tdengine_args` asserts the pod label and both TDengine egress selectors.

## MDS-I23 — Lease-guarded writer pods receive all-destination egress

- **Severity/category:** important · security
- **Status:** partially remediated in the 2026-12-01 working tree; the lab fallback remains configurable.
- **Evidence:** `k8s_control_plane/src/model.rs` (`lease_api_cidr`, `lease_api_ports`); `k8s_control_plane/src/render.rs` (Lease egress); `k8s_control_plane/src/validate.rs`.
- **Failure scenario:** the renderer adds `0.0.0.0/0` egress with no port restriction so the pod can reach the Kubernetes API through service DNAT. A compromised writer can exfiltrate its service-account token, market data, or TDengine credentials to arbitrary destinations, and any configured REST/TDengine URL gains unrestricted reach.
- **Remediation (2026-12-01):** production CRs can set `leaseApiCidr` to the API-server CIDR and `leaseApiPorts` to `[443, 6443]`; the renderer emits a scoped rule. `validate` rejects malformed CIDRs/empty or zero ports. When unset, the lab keeps the existing all-destination rule so OrbStack DNAT continues to work.
- **Remaining:** the production overlay/CR must set the CIDR and ports; the fallback is intentionally not a production default.
- **Regression test:** `history_service_renders_tdengine_args` asserts the scoped CIDR and ports; `history_lease_prefix_renders_a_per_writer_token` covers the lab fallback.

## MDS-I24 — `/health` is static and feed/history task failures are not supervised

- **Severity/category:** important · availability/observability
- **Status:** remediated in the 2026-12-01 working tree.
- **Evidence:** `market_data_system/src/task.rs` (`TaskHealth`, `TaskGuard`); `market_data_system/src/server.rs` (`/health`, `/ready`, `RunningService::failure`); `market_data_system/src/feed.rs`; `market_data_system/src/history/runtime.rs`; `market_data_system/src/history/rest.rs`; `market_data_system/src/main.rs`.
- **Failure scenario:** `/health` always returns 200, and all probes use it. If a feed task panics/exits or the history writer dies while HTTP remains up, the pod stays Ready and receives traffic. `JoinHandle`s are only awaited during explicit shutdown; errors/panics are not watched. A server task error is merely logged.
- **Current controls:** `/ready` correctly reports stale symbols, and the operator has a separate feed-readiness condition.
- **Remediation (2026-12-01):** feed tasks, the history writer, the REST tail and the HTTP task register a `TaskGuard`. A guard dropped before `TaskHealth::begin_shutdown` (normal return or panic) marks the task failed; `/health` returns `503` with the task state and `/ready` returns `503` with `tasks_healthy=false`. `RunningService::failure()` exposes a watch receiver and the binary exits with an error so Kubernetes restarts the pod instead of serving from a dead feed. The spool actor is registered and its death is detected from the writer's 1s tick. Startup binds the HTTP listener before spawning tasks, so a bind failure cannot leak detached feeds. `/health` is process/task liveness; per-symbol feed readiness remains on `/ready` and the operator's `FeedReady` condition, preserving the existing choice not to drain all WebSocket clients during an upstream outage.
- **Regression test:** `a_feed_task_exit_fails_health_and_readiness`, `a_panicking_task_is_supervised`, `a_dropped_guard_marks_the_task_failed` and `the_failure_watch_fires_once`.

## MDS-I25 — NATS production authentication/mTLS is not exposed, and URLs are logged/rendered verbatim

- **Severity/category:** important · security
- **Status:** confirmed missing capability; credential leakage is conditional on URL contents.
- **Evidence:** `market_data_system/src/main.rs:47-54`; `market_data_system/src/nats_source.rs:58-93`; `k8s_control_plane/src/render.rs:1414-1422,1482-1497`; `k8s_control_plane/src/validate.rs:454-474`.
- **Failure scenario:** the source calls `async_nats::connect(&spec.url)` and exposes no credentials/NKey/JWT/client-cert/CA options. `tls://` is accepted, but private-CA/mTLS and authenticated production NATS cannot be configured through this service. The raw URL is logged and copied into the ConfigMap/pod args; if an operator places secret userinfo in it, it leaks even though the current client path has no first-class credential wiring.
- **Current controls:** TLS scheme validation, NetworkPolicy-scoped NATS egress, and lab documentation that auth is deferred reduce accidental exposure. They do not provide production NATS identity.
- **Fix:** add Secret-mounted `ConnectOptions` credentials/NKey/mTLS/CA support, redact URLs in logs, and keep only a non-secret endpoint in the CR/ConfigMap.
- **Regression test:** mock authenticated TLS NATS or unit-test option construction; assert logs/rendered args contain no credentials and failed auth is surfaced.

## MDS-I26 — Queue bounds are counts, not bytes, and do not match the 512 Mi/4,096-connection deployment budget

- **Severity/category:** important · performance/security risk
- **Status:** remediated for queued bytes in the 2026-12-01 working tree; 4,096 × 1,024 remains a rejection case; #18b measured the 4,096×4 / 16×1,024 tiers and byte budget (2026-12-09).
- **Evidence:** `market_data_system/src/session.rs` (`QueueBudget`, `forward_mux`); `market_data_system/src/config.rs` (`max_queue_bytes`, `max_total_queue_bytes`); `market_data_system/src/feed.rs` (queue-byte metrics); `market_data_system/benches/ws_fanout.rs`.
- **Failure scenario:** a 1,024-entry queue can hold 1,024 large depth/combined frames, not 1,024 pointers to one immutable payload. Combined wrapping still allocates one contiguous envelope per client (the former MDS-I16 write copy is removed). At 4,096 connections, moderate per-client backlog can exceed the default 512 Mi limit even before millions of subscription tasks. The HPA is CPU-only, so an idle-but-nonreading population may not trigger scale-out.
- **Remediation (2026-12-01):** every outbound frame, control response and kline snapshot reserves bytes against a per-connection cap (`--max-queue-bytes`, default 1 MiB) and a process-wide cap (`--max-total-queue-bytes`, default 256 MiB). Reservation is CAS-based and released on write, send failure or session drop; `/metrics` exposes `queue_bytes`/`queue_bytes_peak`. A byte-budget failure closes with 1013. The fan-out benchmark now sizes its budgets for the requested client tier.
- **Capacity evidence:** a 4,096-client exact run (100 updates, one `bookTicker` stream per client) delivered 409,600/409,600 frames with zero errors/EOFs/closes: 31.4 ms feed window, 194.6 ms drain, 13.06M frames/s feed-window and 1.81M frames/s end-to-end.
- **Remaining:** the 4,096 × 1,024 aggregate is intentionally rejected by the 16,384 receiver budget; #18b measured the 4,096×4 / 16×1,024 tiers and frame-byte budget (2026-12-09); HPA scaling on queue pressure and the large-frame/slow-consumer soak remain follow-ups.
- **Regression test:** `queue_budget_counts_bytes_per_connection_and_globally`; the stress result is recorded in `docs/MARKET_DATA_FANOUT_STRESS_2026-11-30.md`.

## MDS-I27 — Security/performance behavior is mostly untested, and metrics cannot localize saturation

- **Severity/category:** important · testing/observability
- **Status:** confirmed coverage gap.
- **Evidence:** `market_data_system/tests/ws.rs:420-479,712-765`; `market_data_system/tests/history.rs:90-95,126-199`; `market_data_system/src/feed.rs:247-316`; `market_data_system/src/server.rs:350-390`.
- **Failure scenario:** static-page checks assert substrings rather than browser/security behavior; the conflation test expects a dropped update; the TDengine test silently skips without a database; there are no tests for Origin/Host, connection races, ping/pong, oversized/control churn, queue-byte limits, reconnect loss, late data, failed-write cursor recovery, lease fencing, or policy compatibility. `queue_depth` is a global last-writer value, not per-connection/histogram data; there are no rejection/decode/source-reconnect/spool-error/lease-state metrics.
- **Current controls:** CI runs fmt, Clippy, locked tests, and Aeron tests (`.github/workflows/ci.yml:35-40,127-129`). That catches regressions in covered happy paths, not abuse or failure recovery.
- **Fix:** add the regression tests named in this report and metrics for admitted/rejected handshakes, per-connection/global queue bytes, decode errors, reconnects, source loss, spool failures/lag, lease ownership/transitions, DB latency/retries, and task exits. Make skipped integration tests visible in CI.
- **Regression test:** a dedicated security/failure suite must fail on the current defects and run in CI; report TDengine-gated skips explicitly.

---

# Suggestions

## MDS-S01 — Validate REST-tail/TDengine URLs and redirect behavior

- **Severity/category:** suggestion · security hardening
- **Status:** risk; not a request-controlled SSRF in the current API.
- **Evidence:** `market_data_system/src/main.rs:145-147,198-204`; `market_data_system/src/history/rest.rs:194-251`; `market_data_system/src/history/tdengine.rs:40-80`.
- **Scenario:** both base URLs are operator/CR-controlled, not `/bars` parameters, so an ordinary remote client cannot choose an SSRF target. However, default redirect following, unrestricted schemes/hosts, unencoded REST symbol interpolation, and broad writer egress increase the impact of a malicious/compromised upstream or configuration writer.
- **Fix:** parse URLs, require HTTPS outside explicit lab mode, allow-list expected hosts, disable redirects or revalidate every hop, and use query parameters rather than string interpolation.
- **Test:** reject userinfo/unexpected schemes/loopback in production mode and verify redirects cannot escape the allow-list.

## MDS-S02 — Improve supply-chain reproducibility and advisory scanning

- **Severity/category:** suggestion · supply chain
- **Status:** confirmed hardening gap; advisory status unknown.
- **Evidence:** `market_data_system/docker/k8s.Dockerfile:14,37-39,41`; `market_data_system/docker/k8s-history.Dockerfile:12,23,25`; `.github/workflows/ci.yml:11-15,35-40`; `market_data_system/Cargo.toml:17-19`.
- **Scenario:** runtime/build base images use mutable tags and Docker builds do not pass `--locked`; CI has no Rust advisory scan. The lockfile and exact rusteron pin are good, but image/dependency provenance is incomplete.
- **Fix:** pin base images by digest, build with `--locked`, add `cargo audit`/`cargo deny` in CI, and generate an SBOM for release images.
- **Test:** reproducible build/policy job fails on mutable image references or known advisories.

## MDS-S03 — Strengthen archive/JSONL durability and rotation handling

- **Severity/category:** suggestion · correctness/operability
- **Status:** confirmed behavioral limitations.
- **Evidence:** `market_data_system/src/archive.rs:72-103`; `market_data_system/src/source.rs:122-207`; `market_data_system/README.md:216-220`.
- **Scenario:** archive `flush()` does not `sync_data`, so “complete prefix” is not a power-loss durability guarantee. JSONL follows the open inode forever and detects truncation only by length; rename/replacement or truncate-and-regrow to an equal/larger size can be missed. `read_line` has no line-size cap for untrusted replay files.
- **Fix:** document process-crash vs power-loss semantics or fsync archives, track inode/device and a content marker for rotation, and cap replay line bytes.
- **Test:** rotate/truncate a followed file and assert replay resumes correctly; oversized replay line is rejected with a metric.

## MDS-S04 — Avoid saturating/colliding public trade IDs

- **Severity/category:** suggestion · correctness
- **Status:** confirmed arithmetic limitation at extreme log positions.
- **Evidence:** `market_data_system/src/protocol.rs:262-271`.
- **Scenario:** `log_index * 1e9 + ordinal` saturates. At very large log indices, different fills can share an ID; ordinal values at/above 1e9 can also collide across adjacent logs.
- **Fix:** enforce and document the ordinal bound, or encode the pair as a string/object while retaining a stable numeric hash for clients that require one.
- **Test:** boundary values around `u64::MAX / 1e9` and large ordinals remain unique.

## MDS-S05 — Make spawned task lifetime and shutdown explicit

- **Severity/category:** suggestion · async correctness/operability
- **Status:** critical-task supervision remediated in the 2026-12-01 working tree; transport-source task joins remain.
- **Evidence:** `market_data_system/src/task.rs`; `market_data_system/src/server.rs`; `market_data_system/src/source.rs`; `market_data_system/src/nats_source.rs`; `market_data_system/src/archive.rs`; `market_data_system/src/aeron_source.rs`; `market_data_system/src/session.rs`.
- **Scenario:** source/archive/session/forwarder/Aeron handles are detached and not joined. Quiet JSONL/NATS tasks can outlive `RunningService::shutdown` in library use; aborted subscription guards clean up only when scheduled. The process runtime eventually cancels them, but tests/embedders and graceful-drain guarantees do not.
- **Remediation (2026-12-01, partial):** feed, history writer/spool/REST and HTTP tasks are supervised with drop guards and drive `/health`/process exit. `RunningService::shutdown` calls `begin_shutdown` before stopping, so controlled drain is not reported as failure. The HTTP listener is bound before task spawn, avoiding leaked feeds on a bind error.
- **Remaining:** source/archive/session tasks still rely on their channel receiver dropping rather than an explicit stop/join; a quiet JSONL source task can outlive a library shutdown until the runtime stops. Add an owned stop channel and bounded join for those adapters.
- **Test:** `a_feed_task_exit_fails_health_and_readiness`, `a_panicking_task_is_supervised` and the existing shutdown tests cover the supervised critical set.

## MDS-S06 — Align historical interval/fallback/window behavior and response headers with the documented contract

- **Severity/category:** suggestion · API correctness/interoperability
- **Status:** remediated in the 2026-12-01 working tree.
- **Evidence:** `market_data_system/src/server.rs` (`parse_history_interval`, `global_rollup_source`, `range_rollup_source`, `klines`, `bars`); `market_data_system/src/history/query.rs`.
- **Scenario:** arbitrary `<ms>` intervals can pass parsing but return `503` when `tdengine_interval` does not support them; `/bars` does not fall back to 1m when 5m is empty; native windows start at the caller's exact timestamp rather than an interval boundary, so aligned stored rows can be missed. `/klines` omits documented revision/ETag/next headers.
- **Remediation:** `parse_history_interval` rejects unsupported intervals (and `1w`/`1M`) at the edge; both `/klines` and `/bars` select a range-aware 5m→1m source and fail closed on a probe error; native start/end bounds align down to the interval, an explicit end open time is inclusive, end-only ranges keep `limit-1`, and `includeOpen=false` clamps to the last sealed window and still returns `limit` bars for a default "last N" request. `/klines` carries `X-Bar-Schema`, `X-Bar-Sealed-Through`, `X-Bar-Revision`, `ETag` and `X-Bar-Next` when the requested range is truncated by `limit`; `/bars` carries the same schema/watermark/revision/ETag headers.
- **Test:** `native_ranges_align_to_windows_and_honour_include_open` covers unaligned bounds, inclusive end, end-only `limit-1`, `includeOpen=false` and the default last-N sealed shift; `rollup_range_probe_errors_return_503_instead_of_falling_back` covers the range probe.

---

# TDengine schema and SQL review

This addendum reviews every history SQL construction/execution path (`history/tdengine.rs`, `state.rs`, `query.rs`, `rest.rs`, `spool.rs`, `runtime.rs`, `builder.rs`, the `/klines` and `/bars` handlers), the TDengine lab/HA manifests, the history renderer, and the schema/query contract in `docs/HISTORICAL_BARS.md`. It is a static review of the current working tree, including the concurrent remediation changes as context. **No live TDengine was available**: the gated integration target remains skipped, and engine-version behavior below is based on TDengine's documented 3.x semantics plus the checked-in 3.3.6.13 deployment target. No production code was changed.

New IDs in this section are **MDS-SQL01–MDS-SQL11**. Existing MDS IDs are cross-referenced rather than duplicated; the table after the new findings records SQL-specific refinements and the current status of in-progress fixes.

## New findings

### MDS-SQL01 — Rollups fabricate trade-id pairs by aggregating log and ordinal independently

- **Severity/category:** important · correctness/provenance
- **Status:** remediated in the 2026-12-01 working tree and live-tested on TDengine 3.3.6.13.
- **Evidence:** `market_data_system/src/history/tdengine.rs` now selects
  `MIN(first_log * 2^32 + first_ord)` and `MAX(last_log * 2^32 + last_ord)` as one exact
  `DECIMAL(38,0)` composite per extreme and decodes it into a single pair; `query::rollup_bars`
  keeps a lexicographic `(log, ordinal)` extreme pair from one child row.
- **Scenario:** two children can have `(first_log=9, first_ord=100)` and `(first_log=10, first_ord=5)`.
  Independent minima produce `(9,5)`, which is not either child's trade ID. Independent maxima can
  likewise combine the log from one child with the ordinal from another. Out-of-order log positions
  are possible when late fills revise an older event-time window. `/bars?interval=30m` then
  publishes a nonexistent trade pair, and a revised 1m/5m row can carry a fabricated cursor.
- **Remediation:** the composite pair is exact in `DECIMAL(38,0)` (a 96-bit log/ordinal pair needs
  95 bits) and both components come from the same child row. `FIRST`/`LAST` were rejected because
  they follow row/time order, not the log position a late revision can invert. The Rust reference
  rollup applies the same rule so late-window re-derivation cannot drift from SQL.
- **Regression test:** `rollup_query_decodes_one_pair_from_each_extreme_child` decodes a composite
  SQL row and asserts both `f`/`L` pairs; `rollup_keeps_trade_pairs_row_coherent` covers crossed
  child rows in Rust; the gated TDengine test reads `f=[2,0]`/`L=[4,0]` from a live 30m rollup.

### MDS-SQL02 — The production renderer cannot request the HA schema documented for TDengine

- **Severity/category:** important · deployment/schema correctness
- **Status:** remediated in the 2026-12-01 working tree.
- **Evidence:** `k8s_control_plane/src/model.rs` (`MarketDataHistory`); `k8s_control_plane/src/render.rs`; `k8s_control_plane/src/validate.rs`; `market_data_system/src/history/tdengine.rs` (`verify_schema`).
- **Scenario:** the first writer in the production profile creates `market_bars` with one replica and one vgroup. `IF NOT EXISTS` silently preserves that non-HA database after the three-dnode StatefulSet is installed, so history has no vgroup Raft redundancy and poor capacity distribution while the manifest claims `REPLICA 3`.
- **Remediation (2026-12-01):** the CRD exposes `replica`, `vgroups`, `keepDays` and `autoCreate`; the renderer emits `--tdengine-replica`, `--tdengine-vgroups`, `--tdengine-keep-days` and `--tdengine-auto-create`. Startup verifies the actual database precision/KEEP/replica/vgroups/cache and refuses a writer whose configured replica/vgroups/KEEP is higher than the database. Validation rejects zero replica/vgroups/KEEP and replica greater than vgroups, and warns when a writable auto-created database is below replica 3. Production CRs must set `replica: 3`, `vgroups: 3`, `autoCreate: false`.
- **Regression test:** `history_service_renders_tdengine_args` asserts the exact rendered flags and HA label; the gated `tdengine_verifies_an_operator_managed_schema_without_writes` verifies a real schema.

### MDS-SQL04 — Audit/gap rows can overwrite each other within one microsecond

- **Severity/category:** important · durability/audit integrity
- **Status:** remediated in the 2026-12-01 working tree.
- **Evidence:** the database is microsecond precision (`market_data_system/src/history/tdengine.rs:97-103`). `bar_state`, `bar_gaps` and `bar_revisions` use `NOW` as their sole row key (`state.rs:107-115,146-155,167-172`; schemas at `tdengine.rs:120-145`). TDengine 3.x replaces an existing row when the same subtable timestamp is inserted again.
- **Scenario:** concurrent live/REST gap notices, two revision intervals, or an open/close pair can receive the same microsecond timestamp. The later write replaces the earlier audit/gap row. A lost close can leave a gap apparently open; a lost open can hide a real hole; a revision audit can disappear while the revised bar remains.
- **Current mitigation:** revisions use a `COUNT(*)` pre-check and gaps are reduced by newest `(start,end)` notice, but there is no unique logical key, timestamp allocator or writer serialization across the live and REST tasks. The revision pre-check also has no secondary index on `(open_ts,rev,i)` and scans retained audit rows.
- **Remediation (2026-12-01):** `state::audit_ts_us()` allocates a strictly increasing microsecond timestamp from a process-wide `AtomicU64`; `bar_state`, `bar_gaps` and `bar_revisions` inserts use it instead of `NOW`. The live writer and REST tail also share the per-symbol merge lock, so gap/revision writes do not race within the process.
- **Recommendation:** allocate a monotonically increasing per-symbol audit timestamp under a lock/fence, or use a schema whose row key includes the logical audit identity. Nanosecond precision would reduce but not eliminate the race and requires a database migration. Ensure retries remain idempotent.
- **Regression test:** `audit_timestamps_are_strictly_increasing` covers the allocator. A real-TDengine concurrent gap/revision test remains a live acceptance item.

### MDS-SQL06 — `bar_state` is append-only at 1 Hz, not one current row per symbol

- **Severity/category:** important · performance/storage/operations
- **Status:** confirmed defect by code path and capacity arithmetic.
- **Evidence:** the writer checkpoints every one-second tick (`market_data_system/src/history/runtime.rs:290-340`), and `write_state` always inserts a new `NOW` row (`state.rs:96-115`). The schema has no current-row key or pruning path (`tdengine.rs:120-126`). This contradicts the “one current row per symbol” contract in `docs/HISTORICAL_BARS.md:1226-1228`.
- **Scenario:** each symbol generates 86,400 state rows/day and about 31.5 million/year, versus about 525,600 annual 1m bars. `CACHEMODEL 'last_row'` may accelerate the newest lookup but does not reduce write amplification, retained rows, backup size or retention work. A short configured KEEP bounds growth but can also expire the only state row during a prolonged outage.
- **Current mitigation:** latest-row reads use the timestamp index, KEEP bounds retention, and state writes are small. No compaction/update/pruning mechanism exists.
- **Recommendation:** checkpoint only on meaningful changes and implement a single-current-row lifecycle (fixed logical key with safe retention handling, or periodic pruning in a metadata database whose retention matches the state contract). Bound historical state rows independently of bar retention.
- **Regression test:** run N checkpoint ticks and assert the retained state-row count stays bounded; restore after a pause and assert the current cursor/watermark remains readable.

### MDS-SQL07 — UTC day rollups depend on an unverified TDengine server timezone

- **Severity/category:** important · correctness/deployment
- **Status:** remediated in the 2026-12-01 working tree.
- **Evidence:** `market_data_system/src/history/tdengine.rs` (`tdengine_interval`); unit test and live TDengine query.
- **Scenario:** a non-UTC adapter/server produces local-midnight `_wstart` values. The Rust dense grid is aligned to fixed 24-hour UTC windows, so shifted rollup rows do not match `by_open`; the handler drops real aggregates and emits synthetic bars. TIMESTAMP decoding can also fail if the adapter returns a non-`Z` offset.
- **Remediation (2026-12-01):** UTC `1d`/`3d` now use `INTERVAL(24h)`/`INTERVAL(72h)`, which are fixed-width and independent of the TDengine server timezone. The API still accepts only UTC `timeZone` values, so the Binance response shape/windows are unchanged. Live TDengine 3.3.6.13 returns `2026-12-01T00:00:00Z` for the 24h window.
- **Regression test:** `rollup_windows_cover_the_binance_set` pins the 24h/72h mapping.

### MDS-SQL10 — Open gap notices age out under the same KEEP as bars

- **Severity/category:** important · durability/observability
- **Status:** remediated in the 2026-12-01 working tree for the writer-active path.
- **Evidence:** `market_data_system/src/history/runtime.rs` (`gap_refresh_due`, periodic refresh); `market_data_system/src/config.rs` (`gap_refresh_secs`); CLI `--history-gap-refresh-secs`.
- **Scenario:** an ingestion hole remains unrepaired longer than the configured retention. Its notice is deleted even though it still describes missing data. Once gap-gated reads are enabled, the service can silently smooth the range; today it loses the diagnostic header as well.
- **Remediation (2026-12-01):** the writer re-appends every open gap notice at `--history-gap-refresh-secs` (default 86,400) while it is running, preserving the `(interval, start, end)` logical identity and newest-open-wins close semantics. The refresh keeps the notice inside `KEEP`; a separate audit database is not required for an active writer.
- **Remaining:** a writer stopped for longer than `KEEP` can still lose notices; an independent-retention audit store or external alert remains the fully durable option.
- **Regression test:** `open_gap_notices_are_periodically_refreshed` uses a one-second cadence and observes the second open row; `gap_refresh_is_periodic_and_zero_disables` covers the schedule/disable logic.

### MDS-SQL11 — Database identifier validation accepts names TDengine rejects

- **Severity/category:** suggestion · schema validation/operability
- **Status:** remediated in the 2026-12-01 working tree.
- **Evidence:** `market_data_system/src/config.rs` (`validate_history_symbol`, `is_reserved_tdengine_identifier`); `market_data_system/src/history/tdengine.rs` (`valid_identifier`).
- **Scenario:** `--tdengine-database 123bars` passes local validation and fails at `CREATE DATABASE`; a reserved-word database name fails similarly. The error is delayed and the REST path/SQL identifier can disagree with operator intent.
- **Remediation (2026-12-01):** identifiers must start with a lowercase ASCII letter or underscore and must not be a TDengine reserved word; database and symbol names share the same rule and fail before any HTTP/SQL call.
- **Regression test:** `identifiers_reject_leading_digits_and_reserved_words` and `history_identifiers_sanitize_hyphens_and_reject_invalid_names`.

## SQL-specific cross-references and current-working-tree context

| Existing ID | SQL review result / refinement | Evidence and regression focus |
|---|---|---|
| **MDS-B03** | Closed in the 2026-12-01 working tree. `inputs_cover_existing` isolates every prior fill by stored cursor, re-derives the window and compares all aggregate/provenance fields; `blocked_windows` retains every independent window per interval. A substituted middle fill is rejected and multiple windows stay protected. | `builder.rs:108-125`; `runtime.rs:631-684,997-1017`. Covered by `substituted_middle_input_cannot_overwrite_a_sealed_window` and `all_independent_blocked_windows_remain_protected`. |
| **MDS-B04** | Remediated. Per-interval persisted cursors, lagging-frontier gaps, dropped-row blocking, startup clamping to each interval's actual `latest_bar`, the 1 Gi `ReadWriteOnce` spool PVC, and live `/history/status` plus `/ready` lag/finality reporting are present. Remaining acceptance is live TDengine validation. | `runtime.rs:188-215,872-882,1065-1109`; `render.rs:1455-1469,1574-1581,1647-1653`. Covered by the empty-spool restart and failed-interval finality tests. |
| **MDS-I01** | Remediated in the 2026-12-01 working tree: one strict TIMESTAMP decoder covers bar/state/gap rows and `open` requires a JSON boolean. See remediated history. | `state.rs:66-89`; `tdengine.rs:644-707`. Mock ISO timestamps **and** `open:true`; unknown types fail closed. |
| **MDS-I02** | Remediated in the 2026-12-01 working tree: sealing and query finality use the deterministic event-time watermark, never wall time or heartbeat freshness. See remediated history. | `builder.rs:95-116,219-252`; `feed.rs:719-846`; `server.rs:368-457`. Stop the feed, advance the clock, and assert no seal/final header advances. |
| **MDS-I03** | Still present and SQL-amplified: `/bars` does not clamp its SQL range, `load_gaps` scans the entire append-only table, each request performs several serial store calls, and `sql()` buffers an unbounded response body under a fixed 10 s timeout. `batch_rows` is only a flush threshold; after an outage `flush_one` can send the whole pending map (up to 10,000 rows) in one statement. | `server.rs:583-595,700-788`; `tdengine.rs:40-44,68-80,176-182`; `runtime.rs:1060-1065`. Bound gap SQL by overlap, paginate, cap bytes/rows, chunk writes at `batch_rows` with per-chunk cursor progress, and parallelize only independent reads. |
| **MDS-I04** | Remediated in the 2026-12-01 working tree: the writer computes a monotonic `MAX(seq)` per materialized interval over windows ending before the repair slice, persists it in `bar_state`, and `/bars?since=` returns `410` with `X-Bar-Oldest-Seq` at or below it. Live and replayed kline frames carry additive `k.seq`/`k.rev`. | `runtime.rs`; `tdengine.rs` (`repair_floor_seq`, `bars_since`); `server.rs`; `protocol.rs`. Covered by `repair_cursor_at_or_below_the_published_floor_fails_closed`, `writer_publishes_a_repair_floor_for_windows_outside_the_slice`, `repair_floor_uses_the_highest_sequence_older_than_the_slice` and `kline_payload_keeps_the_reference_shape_and_adds_provenance`. |
| **MDS-I05** | Remediated in the 2026-12-01 working tree: trade-log adjacency no longer records gaps; only GAP frames, typed source loss/decode and dropped tap events mark inputs incomplete. Loss ranges are never exactly one window wide, so only exact sealed-window rewrites close repairable local gaps; startup and `/history/status` (including read-only) load durable open gaps and hold finality. `bar_gaps` now carries interval/reason/detail (idempotent `ALTER STABLE`; legacy rows decode as feed-wide and the reader falls back to the four-column shape before migration). Interval scoping means a 1s hole does not block a 1m read, while a 1m hole still blocks a derived 30m read. Native `/bars` and `/bars?since=` return `409` with overlapping bounds; `/klines` serves the dense Binance array with `X-Bar-Open-Gaps`. | `runtime.rs:700-740,1120-1220`; `server.rs` (`open_gaps`); `state.rs`; `tdengine.rs` (`bar_gaps` schema); `docs/HISTORICAL_BARS.md`. Covered by `binance_klines_surface_gaps_while_native_bars_fail_closed`, `interval_scoped_gaps_only_block_their_own_series`, `legacy_gap_rows_fall_back_and_decode_as_feed_wide`, `tdengine_upgrades_a_legacy_gap_stable`, `non_trade_log_entries_do_not_create_history_gaps`, `startup_single_window_gap_closes_after_exact_rewrite`, `unrelated_durable_gap_holds_finality_after_full_replay`, `read_only_status_reports_durable_open_gaps` and `benign_reconnect_does_not_hold_history_finality`. |
| **MDS-I06** | Remediated in the 2026-12-01 working tree: `bar_state.fence` is a monotonic token allocated as `max+1`; `upsert_fenced` checks it before and after every INSERT, a stale writer clears pending work and holds finality, and writable history renders one replica with `Recreate`/HPA max 1. | `state.rs`; `tdengine.rs`; `render.rs`. Covered by `stale_writer_fence_is_rejected`, `stale_writer_fence_is_rejected_before_the_insert` and `fencing_clears_pending_and_holds_finality`. Live split-brain takeover remains a lab item. |
| **MDS-I07** | Remediated in the 2026-12-01 working tree: `BackfillOutcome` reports `complete` and `resume_from_us`; Binance `endTime`/short-page semantics and per-`(symbol, interval)` cursors resume at the first unprocessed window. | `rest.rs`. Covered by `page_cap_reports_the_first_unprocessed_window`. |
| **MDS-I08** | Remediated in the 2026-12-01 working tree: live writer and REST tail share a per-symbol merge lock across the existing-row read and upsert; the failed-close retry remains. | `rest.rs`; `runtime.rs`. Covered by `rest_waits_for_the_symbol_merge_lock_before_touching_the_store` and `failed_gap_close_is_retried_on_the_next_poll`. |
| **MDS-I19** | Remediated and live-validated on btcusdt: spool replay streams day files with `BufReader`; `TradeSpool::open` terminates a complete un-terminated record or truncates a torn tail, and replay skips a torn final line. The 1 Gi `ReadWriteOnce` PVC is bound on the one-replica writer, and a post-fill pod deletion replayed the spooled trade. | `spool.rs`; `render.rs`. Covered by three spool-tail tests, the PVC render test and the live btcusdt replay. |
| **MDS-I20** | Remediated in the 2026-12-01 working tree: `auto_create=false` calls a read-only `verify_schema` (database precision/KEEP/replica/vgroups/cache, required columns/tags, child tables, `bar_meta.schema_version`) and issues no DDL/DML. Read-only services run the same gate. | `tdengine.rs` (`verify_schema`); `server.rs`. Covered by `auto_create_false_verifies_without_ddl_or_metadata_writes` and the gated `tdengine_verifies_an_operator_managed_schema_without_writes`. |
| **MDS-I21** | Still present: the CRD/renderer cannot supply Secret-backed TDengine credentials or TLS settings, and the HA manifest's documented `spec.history.credentials` field does not exist. | `model.rs:999-1014`; `render.rs:1546-1558`; `tdengine-ha.yaml:8-14`. Render Secret refs/env and enforce verified TLS outside the lab. |
| **MDS-I22** | Remediated in the 2026-12-01 working tree in both directions: history-enabled market-data pods carry `matching.io/role: market-data`, satisfying the TDengine HA ingress selector, and the rendered egress rule admits both the lab `app: tdengine` pods and the HA `matching.io/role: market-data-history` StatefulSet. | `render.rs` (`market_data_labels`, TDengine egress); `tdengine-ha.yaml`. Covered by `history_service_renders_tdengine_args`. |
| **MDS-S01** | Still applicable: both reqwest clients follow redirects by default and accept operator-controlled schemes/hosts. SQL values/identifiers are otherwise constrained, and errors include only the SQL statement, not HTTP credentials. | `tdengine.rs:40-80`; `rest.rs:142-251`. Disable or revalidate redirects and require HTTPS outside explicit lab mode. |
| **MDS-S06** | Remediated in the 2026-12-01 working tree: `/bars` aligns start/end to interval boundaries, treats an explicit end open time as inclusive, uses `limit-1` for an end-only range, shifts a default "last N" request to the last sealed window when `includeOpen=false`, and selects the same range-aware 5m→1m source as `/klines`. `/klines` now carries ETag and `X-Bar-Next`. | `server.rs` (`klines`, `bars`); `query.rs`. Covered by `native_ranges_align_to_windows_and_honour_include_open`. |

## What is already correct in the SQL/schema path

- **Identifier and literal handling is conservative:** symbols/database names pass through one sanitizer, the binary rejects post-sanitization symbol collisions, table names are prefixed, dynamic string values are escaped, and no request parameter becomes a SQL identifier (`config.rs:20-47`; `main.rs:270-288`; `tdengine.rs:535-565`; `state.rs:32-49`).
- **Exact-decimal storage/readback is sound for in-range values:** bars use `DECIMAL(38,18)`, writes emit canonical scale-18 text, reads cast every decimal/aggregate to `VARCHAR`, and parsing avoids `f64`/`rust_decimal` (`tdengine.rs:107-118,257-265,353-431`; `decimal.rs:16-73`). The MDS-SQL09 pre-write range guard is now present; the read path itself was never lossy.
- **Raw range queries use the right half-open convention and ordering:** `ts >= from AND ts < to`, explicit `ORDER BY ts`, and reverse `LIMIT 1` for previous/latest lookups (`tdengine.rs:214-227,270-288,311-337`). Each symbol has its own child table, so tag cardinality and time-range scans are bounded by the configured symbol catalogue.
- **Writes are grouped per subtable:** one `INSERT` targets one `(symbol,interval)` table, pending rows are keyed by unique window timestamp, and TDengine 3.x duplicate-timestamp replacement makes identical retries value-idempotent (`tdengine.rs:196-211`; `runtime.rs:441-446`). MDS-SQL05 is an acknowledgement-validation gap, not a flaw in that retry shape.
- **Sparse storage and dense serving are separated correctly:** empty windows are not stored, rollups fold only traded children, and previous-close carry-forward happens after the SQL read (`query.rs:38-86,88-137,193-221`). Known-gap and provenance defects above should be fixed without changing that storage model.
- **Repair SQL is bounded:** `bars_since` selects windows overlapping the repair slice under both a
  time range and a SQL `LIMIT`, and the persisted floor rejects cursors that cannot be proven
  repairable (`tdengine.rs`).
- **No production `ALTER`, `DELETE` or arbitrary-SQL endpoint exists.** Schema setup is `IF NOT EXISTS`; `DROP DATABASE` is a test/isolation helper (`tdengine.rs:171-194`). `bar_imports` currently has DDL only—the archive importer/reconciler is explicitly deferred, so restore/import idempotency is not an implemented path to approve.

## Operational unknowns and required live acceptance

### Live deployment validation (2026-12-01)

Deployed to the OrbStack lab (`match-eu-1`) as `matchengine-marketdata:history-arm64-v17`
(manifest digest `sha256:2fc7b586…`), five services (four writers, one read-only global) against
TDengine 3.3.6.13. Verified live:

- event-time sealing: `sealed_through = event_watermark - 1500 ms`; `authoritative_finality` flips
  immediately on durable gaps and lag;
- `/klines` and `/bars` served exact 18-decimal values matching `bars_1s`, with
  `X-Bar-Sealed-Through`, `X-Bar-Revision`, per-window `x`, and `seq`/`rev` repair cursors;
- a gbpusd writer holding 104,464 legacy durable gaps stayed `input_incomplete=true` and non-final
  while the read-only global reported the same set; `/bars` over that range returned
  `X-Bar-Open-Gaps` plus synthetic windows before the fail-closed change; native `/bars` now
  returns `409` with the bounds and `/klines` returns the dense array with the header. The persisted
  `last_ord` reached `i32::MAX` and remained readable;
- deleting the TDengine pod produced an immediate `503 {"error":"store unavailable"}` (no silent
  empty fallback) and the same query returned the stored bar after recovery, with btcusdt finality
  intact.

Two deployment-only defects were found and fixed:

1. **Reserved `keep` column:** `SELECT CAST(keep AS VARCHAR) FROM information_schema.ins_databases`
   is a syntax error on TDengine 3.3.6.13; the column must be backtick-quoted. Fixed in
   `tdengine.rs` with `retention_statement` and a unit regression; deployed as v16.
2. **`bar_state.first_ts` ahead of stored bars:** legacy state rows could carry the first trade an
   older writer observed, so `/klines` classified every earlier range as pre-listing and returned
   `[]`. Startup now reconciles the checkpoint with the earliest stored 1s row (keeping an older
   checkpoint across retention purges), logs the change, and persists the corrected value. Live:
   `state_first_ts=2026-12-01T01:07:50Z` reconciled to `2026-11-26T15:25:00Z`; the 2026-11-28 range
   served again. Deployed as v17.

Still unverified live at the time: `410 Gone` (the lab's `KEEP 3650d` with five days of data cannot
produce a wholly expired post-listing range), multi-tier `KEEP`, `REPLICA 3`/VGROUP placement, and
non-UTC `INTERVAL` windows. These remain covered by integration tests and the SQL remediation queue.
The 2026-12-15 #2 acceptance pass closed the single-tier short-`KEEP` `410`, duplicate-timestamp/
audit-allocator, three-dnode `REPLICA 3`/`VGROUPS 3` (including a three-mnode K8s profile) and
non-UTC `INTERVAL(24h)` checks; multi-tier `KEEP` remains rejected by design rather than guessed.

**Fence/restart live check (2026-12-01, `history-arm64-v18`).** Deploying the new writer to
`me-btcusdt-marketdata` upgraded `bar_state` in place with `fence BIGINT`. The writer allocated
fence 1, reported `authoritative_finality=true`, and continued writing state. A manual
`bar_state_btcusdt` row with fence 99 made the next upsert log
`history writer fenced; restart required to rebuild from durable rows`; `/history/status`
immediately reported `input_incomplete=true`, `lagging=true`, `authoritative_finality=false`, and
the durable cursor stopped advancing. Deleting the pod let the replacement read fence 99, allocate
100, and restore `authoritative_finality=true`. A subsequent fill advanced the durable cursor
from 8814 to 8816 and served its kline, proving the writer resumed. That first pass ran on the older
`operator-v105`, which still mounts `/tmp` as an emptyDir, so the intermediate fill at log 8815 was
not replayable. The operator was then rolled to `operator-v106`, the `TradingTerminal` CRD was
applied, and the checked-in RBAC was applied: all four writable services were rolled to
`history-arm64-v18` and now run one `Recreate` replica with an HPA capped at one and a bound 1 Gi
`ReadWriteOnce` history-spool PVC; the global service remains read-only with its rolling fan-out. On btcusdt the writer created `/tmp/market-data-spool/btcusdt/<writer>.trades` on the PVC;
deleting the pod immediately after a fill replayed it from the spool, stored the bar, and advanced
the durable cursor to 8818 with `authoritative_finality=true`. The synthetic fence row was deleted
after the check; normal reads now select the writer's fence-100 state. The REST page-cap, merge-lock
and torn-tail paths remain unit/integration-tested; a true two-writer split-brain drill is still
pending.

**#16 schema/query live check (2026-12-01, TDengine 3.3.6.13).** The gated TDengine tests passed
through a lab port-forward: a pre-#16 `bar_gaps (ts, gap_start, gap_end, open)` stable upgraded in
place with `ALTER STABLE ... ADD COLUMN i/reason/detail`, an interval-scoped open gap round-tripped
through `append_gap`/`load_gaps`, and the exactness test still served 1s/1m/5m/30m bars with
row-coherent `f`/`L`. The test harness now uses a per-run spool directory, because a shared
`/tmp/market-data-spool` let a previous run's trades replay into a fresh test database.
- The HA manifest does not include the lab's IPv4 bridge or adapter-port workaround. Whether the pinned image's adapter is reachable through the IPv4 ClusterIP in that profile is unverified; test it before treating the HA overlay as deployable (`tdengine.yaml:526-575` versus `tdengine-ha.yaml:116-158`).
- Restore/import behavior cannot be audited beyond the unused `bar_imports` DDL. Add a real import/restore idempotency suite when that phase is implemented.
- The working tree changed during this review. Evidence line numbers above refer to the files as read for this addendum; rerun the focused tests and `git diff --check` after concurrent remediation lands.

## SQL remediation priority

1. **Before relying on durable history:** MDS-SQL09, MDS-SQL05 and the MDS-B04 upgrade-reconciliation case are remediated in the 2026-12-01 working tree and live-validated on TDengine 3.3.6.13; `410`, HA placement and timezone behavior remain integration-tested only.
2. **Before production HA:** MDS-SQL02 (rendered/verified replica and storage policy), MDS-SQL07
   (UTC window contract), MDS-I22 (HA label) and the MDS-I23 production CIDR/ports are remediated in
   the 2026-12-01 working tree; MDS-I21 credentials/TLS remain open.
3. **Before serving authoritative native history:** MDS-SQL01, MDS-I04, MDS-I05 and MDS-S06 are
   remediated in the 2026-12-01 working tree. MDS-I01/I02, MDS-SQL03 and MDS-SQL08 are also
   remediated in the working tree.
4. **Before long-running deployment:** MDS-SQL06 remains open; MDS-SQL10 uses daily open-gap
   refresh while the writer is active; MDS-SQL11 is remediated in the working tree.

---

# What is already good

- **Protocol parsing is constrained:** symbol names are validated for filesystem use (`main.rs:220-245`), stream names are whitelisted, request IDs are typed/bounded, subscription requests validate atomically, and public extension streams default off (`protocol.rs:98-139,189-225`; `config.rs:269-271`).
- **Handshake/frame basics are sound:** Actix verifies GET/Upgrade/version/key; `actix-ws` defaults received frames to 64 KiB and validates text UTF-8. The service does not enable unbounded continuation aggregation.
- **Backpressure primitives exist:** broadcast channels and outbound queues are bounded; sequenced streams close on broadcast lag; latest-value streams drain to newest; snapshot subscription attaches the receiver before reading cache to avoid a snapshot/delta race (`session.rs:370-451,474-541`).
- **Core security boundaries are explicit:** the service has no order-entry/destructive route, runs as non-root with dropped capabilities/read-only root/seccomp, mounts no service-account token except Lease writers, and grants those writers only namespace Lease verbs (`render.rs:1583-1592,1630-1640,1686-1697`; `deploy/rbac.yaml:251-283`).
- **TDengine identifiers and decimals are carefully handled:** identifiers are restricted to lowercase ASCII/digits/underscore, values are typed/escaped, DECIMAL writes are canonical 18-digit text, reads cast to VARCHAR, and the strict parser avoids `f64`/lossy decimal types (`tdengine.rs:336-414,518-547`; `decimal.rs:16-73`).
- **Blocking I/O is mostly isolated:** Aeron's `!Send` handles and spool file/fsync work run on blocking threads; JSONL/archive use async file APIs (`aeron_source.rs:60-74`; `spool.rs:176-199`; `source.rs:127-132`).
- **The test page uses safe DOM APIs:** dynamic values use `textContent`, scripts are same-origin, and CSP blocks framing/foreign scripts (`web/app.js:74,137-154,359-386`; `server.rs:59-63`).
- **Functional coverage is useful:** snapshots, multi-symbol control, fast/terminal separation, exact fast streams, replay, and Aeron request round-trips are tested. CI runs locked tests and Clippy.

---

# Prioritized remediation plan

## P0 — before production traffic or history reliance

No P0 code defect remains open. MDS-I01/I02, MDS-SQL09, MDS-B01–B04 and MDS-SQL05 are remediated in the 2026-12-01 working tree and live-validated on TDengine 3.3.6.13; the remaining HA, timezone and `410` gaps still gate authoritative production history.

## P1 — before exposing the configured 4,096-connection tier

1. **MDS-I09/I10/I11/I12/I14/I15:** atomic admission, Origin/Host policy, all-frame control handling, write deadlines, guaranteed `1013`, global subscription/request budgets, and snapshot debounce.
2. **MDS-I20/I21/I22/I23:** schema verification, HA label and configurable API egress are
   remediated; MDS-I21 Secret/TLS wiring remains open.
3. **MDS-I17/I24:** remediated in the 2026-12-01 working tree (semantic feed validation and critical-task supervision). MDS-I18 is also remediated in history.
4. **MDS-I25:** authenticated/mTLS NATS configuration for any non-lab Profile N deployment.

## P2 — capacity, operability, and assurance

1. **MDS-I26:** add byte-based/global memory admission with measured sizing. MDS-I13/I16 are closed (2026-12-03).
2. **MDS-I04/I05/I27:** complete the `seq`/`rev`/repair-floor contract, fail closed on gaps, and add security/failure tests plus saturation metrics.
3. **MDS-S01–S06:** URL/redirect hardening, supply-chain pins/scans/SBOM, archive durability, task lifecycle, trade-ID bounds, and API conformance.

---

## Explicit unknowns / limits of this audit

- No thousands-of-connections stress run was performed by this audit. The separate `ws_fanout` report measured 2,048 one-stream loopback clients successfully, but not the configured 4,096-connection/1,024-stream aggregate or large/combined-frame byte budget. MDS-I12/I26 are code-backed capacity risks, not claims that the measured 2,048-client run failed.
- No live TDengine was available, so the gated integration test did not execute. Mock runtime probes confirmed timestamp parsing and query behavior; a real 3.3.6 integration pass is still required.
- Multi-host Aeron/NATS failover, private-CA TLS, gateway Origin/auth/rate-limit behavior, and production CNI DNAT semantics were not available on this host. They remain deployment acceptance items.
- `cargo audit` was unavailable; dependency advisory status is unknown. No unsafe code was found in `market_data_system/src/` itself; optional native Aeron code is dependency/FFI surface.
