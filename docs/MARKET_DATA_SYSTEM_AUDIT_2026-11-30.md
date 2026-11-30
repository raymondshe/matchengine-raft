# Market-data system audit — 2026-11-30

## Scope and verdict

Audited `market_data_system/` and its rendered deployment path in `k8s_control_plane/`, with emphasis on WebSocket/API abuse, async correctness, ingestion recovery, TDengine history, leases, REST tail, deployment controls, tests, and observability. The audit itself changed no production source; subsequent remediation is recorded separately under “Remediated findings (history)” and in `TODO.md`. The pre-existing modification to `market_data_system/benches/ws_fanout.rs` was left untouched by the audit; neither the fan-out benchmark nor the soak/stress workload was run as part of the audit. The separate `docs/MARKET_DATA_FANOUT_STRESS_2026-11-30.md` report appeared during the audit and was read only as corroborating context; the original findings below remain based on code, existing tests, and the isolated probes listed here.

**Current verdict: request changes before treating the implementation as production-ready.** The original audit found 4 blocking, 37 important and 7 suggestion-level findings. The 2026-11-30 working tree remediates all four blocking findings and MDS-SQL05; **36 important findings and 7 suggestions remain open**. Remediated findings are preserved under “Remediated findings (history)” rather than counted as active work.

**Remediation status (2026-11-30, working tree):** MDS-B01–B04 and MDS-SQL05 are fixed and covered by regression tests; they are not yet committed or deployed. B01 now rejects zero/unsupported historical intervals before arithmetic or store access. B02 adds typed source-loss/reconnect/decode signals, stale-depth gating, coalesced snapshot requests and boundary-checked recovery. B03 re-derives late windows from exact retained fills and leaves stored rows unchanged when exact inputs are unavailable. B04 advances per-interval durable cursors only after successful upserts, holds/rewinds finality while lagging, reconciles startup cursors against actual rows, and mounts a bounded 1 Gi writer-spool PVC. TDengine write acknowledgement is also tightened (MDS-SQL05): non-2xx statuses and successful responses missing `code` are rejected, so they cannot advance the durable frontier. The operator applies/prunes that PVC with a market-data-only selector so shard data PVCs cannot be selected. Remaining important and SQL findings are still open.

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
They are **fixed in the 2026-11-30 working tree**, with normal CI tests covering
the remediation; they have not yet been committed or deployed.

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


# Important findings

## MDS-I01 — TDengine timestamp strings decode as zero in state and gap tables

- **Severity/category:** important · correctness
- **Status:** confirmed defect; runtime reproduced.
- **Evidence:** `market_data_system/src/history/state.rs:47-92,175-198`; compare the working timestamp decoder in `market_data_system/src/history/tdengine.rs:417-465`.
- **Failure scenario:** `u64_at` only accepts JSON numbers. TDengine REST returns TIMESTAMP values as strings such as `2023-11-14T22:13:20.000000Z`. Consequently `sealed_through_us`, `first_ts_us`, gap bounds, and `noticed_us` become zero. `/bars` falls back to wall time, REST tail starts at the epoch, and `X-Bar-Open-Gaps` filtering sees `0..0`, hiding real gaps.
- **Current controls:** numeric cursor/revision fields still parse, which is why the happy-path integration test can pass. The bar-row decoder handles timestamps, but state/gap accessors do not use it.
- **Fix:** use one strict timestamp decoder for every TDengine TIMESTAMP column, or cast timestamps to an exact numeric representation in these queries. Fail the query if a required timestamp is not parseable.
- **Regression test:** mock REST rows with ISO timestamp strings; assert exact state/gap microseconds and headers. Add a real-TDengine gated case.

## MDS-I02 — Bar sealing and `/klines` finality use wall-clock time, not the event-time watermark

- **Severity/category:** important · correctness
- **Status:** confirmed defect by code path.
- **Evidence:** `market_data_system/src/history/builder.rs:109-133`; `market_data_system/src/history/runtime.rs:309-318,442-447`; `market_data_system/src/server.rs:451-455,614-623`; `market_data_system/src/history/query.rs:116-133,215-219`.
- **Failure scenario:** `seal_due(now_us())` is driven by `SystemTime`, and `/klines` computes `sealed_through = now - seal_lag`. If the feed stops, wall time eventually seals open windows and `x=true` is served even though no newer replicated event proves the window complete. `/bars` attempts a durable watermark but falls back to wall time when state is absent/zero (see MDS-I01).
- **Current controls:** feed heartbeat freshness makes `/ready` false, but history queries and the writer do not gate sealing on it. The design's event-time watermark is not tapped into the history writer.
- **Fix:** feed the replicated status/watermark into the writer and readers; seal only from event time plus lag. On stale feed, keep open windows non-final and return the documented retry/conflict response.
- **Regression test:** stop the feed, advance the test clock, and assert no open window becomes sealed/final; resume with a newer watermark and assert normal sealing.

## MDS-I03 — `/bars` permits unbounded TDengine work and response amplification

- **Severity/category:** important · security/performance
- **Status:** confirmed defect by code path.
- **Evidence:** `market_data_system/src/server.rs:546-606,690-779`; `market_data_system/src/history/tdengine.rs:214-227,245-267,291-309`; `market_data_system/src/history/state.rs:175-198`; `market_data_system/src/history/tdengine.rs:40-44,56-80`.
- **Failure scenario:** unlike `/klines`, `/bars` does not clamp an explicit time range to `limit × interval`. A request with a tiny `limit` and a huge `startTimeUs..endTimeUs` makes TDengine materialize the whole retained range before Rust truncates it. Every `/bars` request also reads the entire append-only `bar_gaps` table. There is no 1 MiB response cap or 1 s query timeout; `reqwest` allows 10 s and unbounded response bodies. One admitted request can consume substantial DB, heap, and worker capacity.
- **Current controls:** symbol/interval validation, a 10,000-result cap after densification, and a 10 s HTTP timeout limit some impact but do not bound DB scan/cardinality or bytes. Gateway rate limits are an assumption, not a service-bound control.
- **Fix:** bound/align the SQL range before querying, add SQL `LIMIT` where semantically correct, paginate gap loading, stream/cap response bytes, use a short query timeout and concurrency admission, and return `400` for ranges that cannot be served within the cap.
- **Regression test:** mock TDengine and assert the SQL range/LIMIT is bounded for `limit=1`; serve an oversized upstream body and assert a controlled `413/503`, not unbounded buffering.

## MDS-I04 — The WebSocket/history repair protocol lacks `seq`/`rev`, and the repair floor is never advanced

- **Severity/category:** important · correctness/API contract
- **Status:** confirmed defect by code path.
- **Evidence:** `market_data_system/src/protocol.rs:408-437`; `market_data_system/src/history/runtime.rs:537-549`; `market_data_system/src/server.rs:606-683`; `market_data_system/src/history/runtime.rs:353-364,398-409`.
- **Failure scenario:** live and replayed kline payloads omit `k.seq` and `k.rev`, although `BarRecord`/`BarRow` carry them and the documented repair protocol requires them. A client cannot reliably detect missed kline updates or call `/bars?since=<last_seq>`. In addition, every `bar_state` write hardcodes `repair_floor_seq = 0`, so only `since=0` is rejected; arbitrarily old cursors receive a partial recent slice instead of `410`.
- **Current controls:** `/bars` can return stored rows, but without the live cursor/floor contract clients cannot prove complete repair. `read_state` errors also default to an empty state (`server.rs:607-612`), fail-open with revision/floor zero.
- **Fix:** include `seq`/`rev` in kline snapshots/live frames, publish a snapshot cursor, compute/persist the repair floor as documented, and return `503` rather than default state on a state-read failure.
- **Regression test:** assert every historical kline has stable `seq`/`rev`; drop an update, repair with `since`, and verify exact reconstruction. Test an old cursor returns `410`, and a state query failure returns `503`.

## MDS-I05 — Gap detection creates false gaps, while known gaps are not fail-closed

- **Severity/category:** important · correctness/observability
- **Status:** confirmed defect by code path.
- **Evidence:** `market_data_system/src/history/runtime.rs:224-260`; `market_data_system/src/server.rs:568-584,775-778`; `market_data_system/src/history/state.rs:158-198`.
- **Failure scenario:** the writer treats a jump between consecutive **trade** log positions as lost frames. Non-trade Raft entries legitimately sit between trades, so ordinary order/cancel/config activity records false open gaps. Conversely, `/klines` never checks `bar_gaps`, and `/bars` only adds a best-effort header that clients may ignore; synthetic flat bars can be served across known missing ranges. MDS-I01 also makes real gap bounds disappear.
- **Current controls:** `history_gaps_detected` and `X-Bar-Open-Gaps` provide diagnostics, and the code comments acknowledge queries are not refused yet. They do not meet a no-silent-holes contract.
- **Fix:** detect holes from a contiguous feed/status watermark or engine event cursor, not log-index adjacency between trades. Make gap reads bounded and exact; return `409` with bounds for affected ranges until repaired, or expose an explicit per-bar completeness field that cannot be ignored.
- **Regression test:** trades at log 1 and log 5 with known non-trade entries produce no gap; an actual dropped trade does. A query overlapping a stored gap returns `409`, then succeeds after an idempotent close.

## MDS-I06 — Lease coordination is advisory but the stale writer can still overwrite newer state

- **Severity/category:** important · correctness/concurrency
- **Status:** confirmed defect by code path; split-brain impact is a deployment-dependent risk.
- **Evidence:** `market_data_system/src/history/lease.rs:121-142,284-332,395-429`; `market_data_system/src/history/runtime.rs:224-331,372-410`; `market_data_system/src/history/tdengine.rs:196-211`; `k8s_control_plane/src/model.rs:1081-1092`; `k8s_control_plane/src/render.rs:1785-1827`.
- **Failure scenario:** the ownership flag is checked before an awaited upsert, with no fencing token or compare-and-set at TDengine. A partitioned old writer can complete an in-flight write after a replacement takes the Lease. While not owner, the old writer still advances in-memory cursors/builders and retains `pending`; if it reacquires, it can flush stale aggregates over newer rows. Clock skew can also make `can_take_over` expire a live holder early. Writer services are not prevented from scaling above one replica.
- **Current controls:** resourceVersion protects the Lease object, and flags gate most flushes/state writes. They do not fence DB writes, clear stale pending state, or enforce a single writer replica.
- **Fix:** add a monotonically increasing fencing epoch and reject stale writes at the storage boundary (or serialize through a single fenced writer); on lease loss stop/rebuild builder state from durable rows; clear pending work; force writer HPA/Deployment max replicas to one until fencing exists.
- **Regression test:** pause renewal, let another identity acquire, complete the old in-flight upsert, and assert the stale row is rejected. Test reacquire after loss does not replay stale pending aggregates.

## MDS-I07 — REST tail advances its high-water mark after hitting the page cap

- **Severity/category:** important · correctness
- **Status:** confirmed defect by code path.
- **Evidence:** `market_data_system/src/history/rest.rs:48-49,257-319,348-429`.
- **Failure scenario:** `backfill` stops after `MAX_PAGES_PER_POLL = 64` but reports only the number written, not whether it reached `to_ms`. If the upstream budget still has tokens, `spawn` treats the poll as complete and advances `last_end` to `to_us`. A long outage/first backfill can therefore skip the unprocessed tail permanently. With MDS-I01, the initial range can begin at the epoch, making this especially easy to hit.
- **Current controls:** request-weight budgeting and retrying while throttled/failed help, but a successful truncated page loop is indistinguishable from completion.
- **Fix:** return an explicit `complete/reached_end` result and advance the cursor only to the last contiguous processed boundary. Persist the cursor or recompute from durable state after restart.
- **Regression test:** mock more than 64 pages within budget; assert the next poll resumes at the first unprocessed timestamp rather than jumping to `to_us`.

## MDS-I08 — REST backfill can overwrite a concurrently written live row and can leave gaps open forever

- **Severity/category:** important · correctness/concurrency
- **Status:** confirmed defect by code path.
- **Evidence:** `market_data_system/src/history/rest.rs:277-345`; `market_data_system/src/history/runtime.rs:266-287,503-559`.
- **Failure scenario:** REST checks existing rows and later upserts missing rows while the live writer runs independently. A live row inserted between the check and REST upsert is overwritten without a revision. Separately, if the closing `append_gap(..., false)` fails after a successful REST upsert, the next poll sees the row as already known, skips `persist_group`, and never retries the close.
- **Current controls:** Lease ownership is shared by both tasks but does not serialize them; the comment “live rows are never replaced” is not enforced atomically. Audit rows are not written for REST/live conflicts.
- **Fix:** merge under a per-symbol writer lock or use conditional/fenced storage operations; compare source/cursor before overwrite and route differences through revision auditing. Make gap closure idempotently retryable from known repaired ranges.
- **Regression test:** inject a live upsert between REST read and write; assert live authority/revision behavior. Fail the gap-close write once; rerun and assert the gap closes.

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
- **Status:** confirmed defect by code path.
- **Evidence:** `market_data_system/src/server.rs:846-867,896-900`; `market_data_system/src/session.rs:98-123`.
- **Failure scenario:** multiple Actix workers can all observe `connections < max_connections`, complete handshakes, and increment afterwards. A concurrent connect burst exceeds the configured cap and its memory/task budget. Rejected attempts also have no counter.
- **Current controls:** the global counter and RAII guard enforce the cap in the common case and clean up normal disconnects; they do not make admission atomic.
- **Fix:** reserve a permit with `fetch_update`/compare-and-swap or a semaphore before handshake, with an RAII permit released on every error/exit. Track accepted/rejected handshakes separately.
- **Regression test:** synchronize many handshakes at the last slot and assert no more than `max_connections` sessions exist.

## MDS-I11 — A slow reader can pin a session forever; latest-value queue overflow does not close it

- **Severity/category:** important · security/performance/correctness
- **Status:** confirmed defect by code path.
- **Evidence:** `market_data_system/src/session.rs:175-220,222-229,510-537`; `market_data_system/src/server.rs:88-99`.
- **Failure scenario:** `session.text(...).await` and `session.ping(...).await` send into Actix's bounded channel and can wait indefinitely on a client that stops reading. While suspended, the session cannot process pong timeout, 24-hour rotation, stop, or close. In addition, the latest-value `try_send` failure path returns without enqueueing `Close(1013)`, unlike the sequenced-lag path; the session remains open with all forwarders gone.
- **Current controls:** a 1,024-entry outbound queue, eventual forwarder exit, TCP failure, and gateway idle timeouts limit some cases. There is no application write deadline, and the lifetime timer is not independent of the blocked writer.
- **Fix:** perform writes under a bounded timeout, select lifetime/stop independently of write progress, and enqueue/perform `1013` on every queue-full path. Add a close handshake timeout so `session.close` cannot hang shutdown indefinitely.
- **Regression test:** stop reading after a large snapshot, assert `1013`/disconnect within a bound and permit release; repeat during shutdown.

## MDS-I12 — Per-subscription tasks and registry keys permit global amplification

- **Severity/category:** important · security/performance
- **Status:** confirmed defect by code path; magnitude is a load-dependent risk.
- **Evidence:** `market_data_system/src/session.rs:273-307,356-451`; `market_data_system/src/feed.rs:180-245`; `market_data_system/src/protocol.rs:112-125,142-163`; `k8s_control_plane/src/model.rs:1184-1196`.
- **Failure scenario:** every `(connection, stream)` spawns a Tokio task and broadcast receiver; there is no global subscription/task cap. At 4,096 connections × 1,024 streams this is millions of receivers/tasks. `parse_stream` also accepts arbitrary `kline_<ms>` intervals, including unconfigured ones, so clients can create many distinct registry keys and churn them even with a small symbol catalogue.
- **Current controls:** per-connection stream caps, the global connection cap, and `SubscriptionGuard` cleanup bound each connection but not aggregate cardinality. The configured 4,096/1,024 deployment magnifies the issue.
- **Fix:** enforce a global receiver/task/key budget, constrain kline subscriptions to configured/materialized intervals, consider one multiplexed forward task per connection, and apply churn/rate limits.
- **Regression test:** two connections individually within per-socket limits but jointly above the global budget; the excess receives a policy rejection and registry/task counts stay bounded after churn.

## MDS-I13 — Terminal conflation/budget can discard the final update with no delayed flush

- **Severity/category:** important · correctness
- **Status:** confirmed defect; existing test encodes the drop behavior.
- **Evidence:** `market_data_system/src/session.rs:484-526`; `market_data_system/tests/ws.rs:712-765`.
- **Failure scenario:** after draining to the newest value, the forwarder drops it if the 100 ms window or per-second budget has not elapsed, then waits for another broadcast. If the market goes quiet, that newest BBO/partial-depth value is never sent. The terminal can remain stale indefinitely until another update arrives.
- **Current controls:** drain-to-latest and the frame budget reduce amplification, and the test explicitly expects the second quick update to be absent. Neither retains a pending value nor schedules a timer. The separate stress report also observed small higher-rate exact-mode misses consistent with latest-value coalescing (`docs/MARKET_DATA_FANOUT_STRESS_2026-11-30.md:100-111`).
- **Fix:** keep one pending latest value and flush it at the deadline/budget refill; never drop the only pending value.
- **Regression test:** send two quick BBOs, then no more; assert the newest arrives once after the window. Repeat at the per-second budget boundary.

## MDS-I14 — WebSocket control handling is incomplete and only text frames are rate-limited

- **Severity/category:** important · protocol correctness/security
- **Status:** confirmed defect by code path.
- **Evidence:** `market_data_system/src/session.rs:181-205,232-267,638-664`; dependency behavior in `actix-ws-0.3.1/src/stream.rs:66-94`.
- **Failure scenario:** client `Ping` frames fall into `Some(Ok(_))` and receive no `Pong`, violating RFC 6455 and potentially breaking proxies/clients. Fragmented text arrives as `Continuation` and is silently ignored rather than aggregated or rejected. Binary frames and Ping/Pong/Continuation traffic bypass the 5/s limiter, enabling control-frame CPU/network churn.
- **Current controls:** Actix caps each received frame at 64 KiB by default, validates UTF-8 text, and the JSON control limiter allows 5 text messages/s. These do not implement protocol completeness or all-frame rate limiting.
- **Fix:** respond to Ping with Pong, explicitly reject unsupported binary/continuation messages or aggregate with a small message cap, count all inbound frames/messages toward rate limits, and close persistent violators.
- **Regression test:** raw-frame tests for Ping/Pong, fragmented text, binary frames, and control floods; assert bounded handling and policy close.

## MDS-I15 — NATS snapshot requests use an unbounded queue with no debounce

- **Severity/category:** important · security/performance
- **Status:** confirmed defect by code path; already identified as a soak risk in `docs/MARKET_DATA_SOAK_DESIGN.md:63-66`.
- **Evidence:** `market_data_system/src/source.rs:65-92`; `market_data_system/src/nats_source.rs:35-39,95-130`; `market_data_system/src/session.rs:386-401`.
- **Failure scenario:** every depth/BBO subscription on an empty/stale cache calls `request`. The NATS `UnboundedSender::send` effectively always succeeds while the receiver exists. If NATS publishing is slow or reconnecting, repeated subscribe/unsubscribe churn across many connections grows memory without bound and can storm the engine once connectivity returns.
- **Current controls:** the 5 text-control/s per connection and Aeron's bounded queue help, but there is no per-symbol debounce/coalescing or global request budget.
- **Fix:** use a bounded queue and a per-symbol pending/coalescing requester (one request per stale episode, with retry/backoff). Apply a global request rate cap.
- **Regression test:** thousands of small churn iterations with a blocked NATS publisher; assert pending requests per symbol stay at one and the queue never grows.

## MDS-I16 — Fan-out hot paths copy payloads per client and serialize snapshots under the shared state lock

- **Severity/category:** important · performance/concurrency
- **Status:** confirmed defect by code path; impact is a load-dependent risk.
- **Evidence:** `market_data_system/src/session.rs:207-211,403-424,544-567`; `market_data_system/src/feed.rs:634-690,751-793`; `market_data_system/src/server.rs:319-340`.
- **Failure scenario:** the writer converts every shared `Bytes` frame to a fresh `Vec`/`String`, negating serialize-once sharing for raw sockets. Subscribe-time depth snapshots and up to 1,000 klines are JSON-encoded while holding `SharedState`, blocking the feed and all other subscribers for that symbol. Combined-stream wrapping adds another per-client allocation. Large snapshots therefore amplify CPU, memory, and lock contention across clients.
- **Current controls:** payloads are initially encoded once and broadcast as `Bytes`; some snapshot level copies are cloned outside locks. The final write copy and snapshot encoding under lock remain.
- **Fix:** construct `actix_ws::Message::Text`/`ByteString` from `Bytes` without a byte copy where supported; clone only compact snapshot inputs under the lock and encode after releasing it; cache/reuse immutable snapshot encodings when safe.
- **Regression test:** allocation/benchmark test for raw and combined frames; concurrent subscribe during feed updates asserts bounded lock hold and no lost boundary.

## MDS-I17 — Feed identity and stream/body consistency are not validated

- **Severity/category:** important · correctness/trust boundary
- **Status:** confirmed missing validation.
- **Evidence:** `market_data_system/src/feed.rs:477-505`; `market_data_system/src/nats_source.rs:101-120`; `market_data_system/src/main.rs:220-268,403-460`.
- **Failure scenario:** the feed labels every decoded body with the configured `SymbolSpec` without checking `MarketMessage.symbol_id`, and NATS checks only that the subject suffix is in the numeric stream range, not that it equals the decoded `message.stream`. A wrong `--symbol` id, duplicated symbol id, bad JSONL file, or contaminated NATS subject can silently publish another instrument's data under the configured symbol. `/ready` can still become true.
- **Current controls:** CLI symbol-name validation, per-source configuration, and wire decoding exist; they do not prove semantic identity. `Config::symbol` lookup only validates client subscription names.
- **Fix:** validate `symbol_id`, stream id, and body/stream compatibility before dedupe/apply; reject duplicate symbol ids and unsafe/ambiguous NATS prefixes at startup; quarantine mismatches and mark the symbol unready.
- **Regression test:** send a valid wire message with the wrong symbol id/stream/body and assert rejection, a metric increment, and no client payload.

## MDS-I18 — Malformed feed frames are dropped without a gap or completeness signal

- **Severity/category:** important · correctness/observability
- **Status:** confirmed defect by code path.
- **Evidence:** `market_data_system/src/nats_source.rs:112-120`; `market_data_system/src/aeron_source.rs:345-362`; `market_data_system/src/source.rs:184-206`; `market_data_system/src/feed.rs:468-471`.
- **Failure scenario:** malformed NATS/Aeron/JSONL input is logged or emitted as `Err` and skipped. Later valid frames/heartbeats restore readiness, but the missing trade/delta is never recorded. A single corrupt frame can therefore create a permanently incomplete book or tape with no `gaps`/`resyncs` counter.
- **Current controls:** transport decoders reject malformed data rather than panicking, and logs retain local evidence. There is no structured decode-error metric or recovery action.
- **Fix:** count decode errors by source/symbol, treat depth-affecting errors as a loss signal, mark stale/resync, and expose the counter in `/metrics` and alerts.
- **Regression test:** inject malformed input between valid snapshot/delta/trade frames and assert resync plus `decode_errors`/gap metrics.

## MDS-I19 — Spool recovery is fragile and the rendered writer spool is ephemeral/unbounded

- **Severity/category:** important · correctness/performance/deployment
- **Status:** confirmed defects and deployment risk.
- **Evidence:** `market_data_system/src/history/spool.rs:96-129,131-163,176-199`; `market_data_system/src/history/runtime.rs:176-201`; `k8s_control_plane/src/render.rs:1588-1592,1671-1681`; `market_data_system/src/config.rs:115-118`.
- **Failure scenario:** replay reads each whole file with `read_to_string` and collects all retained trades into a `Vec`, so seven days of high-volume trades can exhaust memory/startup time. A torn final JSON line makes startup fail indefinitely; there is no valid-prefix truncation. Append/sync errors are only logged, not surfaced as a health/metric failure. The default `/tmp` `emptyDir` has no size limit or PVC, allowing node disk pressure and losing same-pod recovery on replacement.
- **Current controls:** a blocking actor keeps file I/O off Tokio workers, fsync runs on a cadence, retention pruning exists, and TDengine remains the system of record. These do not provide torn-tail recovery, bounded replay, or durable writer-local storage.
- **Fix:** stream replay with byte/row limits, validate/truncate a torn tail, persist a checksum/commit marker, expose spool errors/lag, mount a size-limited PVC for writers, and alert before disk saturation.
- **Regression test:** partial final line plus valid prefix reopens cleanly; replay a large spool under a memory bound; render-test PVC/sizeLimit and simulate append/fsync failure.

## MDS-I20 — `--tdengine-auto-create=false` still performs DDL and metadata writes

- **Severity/category:** important · correctness/least privilege
- **Status:** confirmed defect by code path.
- **Evidence:** `market_data_system/src/main.rs:154-164,320`; `market_data_system/src/history/tdengine.rs:87-168`; `market_data_system/src/config.rs:66-67`.
- **Failure scenario:** the flag is documented as “verify an operator-managed schema,” but `ensure_schema` skips only `CREATE DATABASE`; it still executes `CREATE STABLE`, `CREATE TABLE`, and `INSERT INTO bar_meta`. A production writer using a DDL-less account fails startup, and schema drift is not actually verified.
- **Current controls:** `IF NOT EXISTS` avoids changing existing objects, but still requires DDL permission and does not verify columns/retention/replica settings.
- **Fix:** implement a read-only verification path that checks required schema/metadata without writes; keep all DDL behind `auto_create=true`.
- **Regression test:** mock SQL capture with `auto_create=false` and assert no CREATE/INSERT; test a DDL-less credential against a real gated TDengine.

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
- **Status:** confirmed manifest mismatch.
- **Evidence:** `k8s_control_plane/deploy/tdengine-ha.yaml:192-223`; `k8s_control_plane/src/render.rs:1314-1334`.
- **Failure scenario:** the policy admits pods labeled `matching.io/role: market-data`. The market-data renderer does not set that label. Under default-deny/enforcing NetworkPolicy, production market-data pods cannot reach TDengine on 6041/6030, so history reads/writes fail despite correct application code.
- **Current controls:** the policy is otherwise narrowly scoped, and lab TDengine has no equivalent policy. No render/policy compatibility test catches the selector mismatch.
- **Fix:** add a stable role label to rendered market-data pods or select their actual app/instance labels; keep the policy narrow and test the combined manifests.
- **Regression test:** render a history service and assert its pod labels satisfy the TDengine ingress selector; run a Kustomize/policy conformance test.

## MDS-I23 — Lease-guarded writer pods receive all-destination egress

- **Severity/category:** important · security
- **Status:** confirmed deployment risk; documented lab CNI workaround.
- **Evidence:** `k8s_control_plane/src/render.rs:1905-1921`; `market_data_system/src/history/lease.rs:156-209`.
- **Failure scenario:** the renderer adds `0.0.0.0/0` egress with no port restriction so the pod can reach the Kubernetes API through service DNAT. A compromised writer can exfiltrate its service-account token, market data, or TDengine credentials to arbitrary destinations, and any configured REST/TDengine URL gains unrestricted reach.
- **Current controls:** only Lease-guarded writers get this rule and the service account is limited to Lease verbs in one namespace. The network egress itself is not least-privilege.
- **Fix:** scope to API-server endpoint CIDRs/ports on CNIs that support it, or use a dedicated proxy/egress gateway; do not ship the lab-wide rule as an unexplained production default.
- **Regression test:** production-rendered writer policy allows only DNS, NATS/TDengine, and the API endpoint; arbitrary internet egress is denied.

## MDS-I24 — `/health` is static and feed/history task failures are not supervised

- **Severity/category:** important · availability/observability
- **Status:** confirmed defect by code path.
- **Evidence:** `market_data_system/src/server.rs:88-99,173-203,236-241,314-317`; `k8s_control_plane/src/render.rs:1559-1576`; `market_data_system/src/feed.rs:441-475`.
- **Failure scenario:** `/health` always returns 200, and all probes use it. If a feed task panics/exits or the history writer dies while HTTP remains up, the pod stays Ready and receives traffic. `JoinHandle`s are only awaited during explicit shutdown; errors/panics are not watched. A server task error is merely logged.
- **Current controls:** `/ready` correctly reports stale symbols, and the operator has a separate feed-readiness condition. Kubernetes liveness/readiness do not use `/ready`, so they do not restart a dead-feed pod.
- **Fix:** supervise critical tasks, expose task-liveness/last-error state, make `/health` process-liveness only, and use a readiness endpoint that requires usable feeds/history as appropriate. Fail fast or trigger controlled restart on critical task exit.
- **Regression test:** inject a feed-task panic/exit and assert readiness fails/restart occurs without taking down healthy symbols unnecessarily.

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
- **Status:** risk based on static capacity arithmetic; intentionally not stress-tested here.
- **Evidence:** `market_data_system/src/config.rs:215-231,247-248,259-277`; `market_data_system/src/session.rs:133,415-424,510-525`; `k8s_control_plane/src/model.rs:1184-1196`; `k8s_control_plane/src/render.rs:1439-1445`; deployment values recorded in `docs/MARKET_DATA_SOAK_DESIGN.md:87-89`.
- **Failure scenario:** a 1,024-entry queue can hold 1,024 large depth/combined frames, not 1,024 pointers to one immutable payload. Combined wrapping is per-client, and MDS-I16 adds a write copy. At 4,096 connections, moderate per-client backlog can exceed the default 512 Mi limit even before millions of subscription tasks. The HPA is CPU-only, so an idle-but-nonreading population may not trigger scale-out.
- **Current controls:** count bounds, latest-value conflation, slow-consumer exits, and a 512 Mi cgroup limit prevent literally unbounded growth. They can still cause OOM/restart and connection loss under the configured maximum. The separate stress report's 2,048-client, one-stream run peaked near 96 MiB with queue/broadcast capacity 4,096 (`docs/MARKET_DATA_FANOUT_STRESS_2026-11-30.md:75-98,175-192`); that is useful evidence for one stream, not for 4,096 connections × 1,024 streams with production queue 1,024 and large/combined frames.
- **Fix:** add per-connection queued-byte limits and global memory admission, size defaults from measured payload distributions, and scale on connections/queue pressure as well as CPU. Keep the 4,096/1,024 combination explicitly unproven until that workload is measured.
- **Regression test:** bounded small test with large frames asserts byte-limit close before memory exhaustion; capacity test documents max connections × queue bytes under the pod limit.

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
- **Status:** confirmed lifecycle limitation.
- **Evidence:** `market_data_system/src/source.rs:127-132`; `market_data_system/src/nats_source.rs:35-43`; `market_data_system/src/archive.rs:36-41`; `market_data_system/src/aeron_source.rs:60-74`; `market_data_system/src/session.rs:222-229`; `market_data_system/src/server.rs:88-99`.
- **Scenario:** source/archive/session/forwarder/Aeron handles are detached and not joined. Quiet JSONL/NATS tasks can outlive `RunningService::shutdown` in library use; aborted subscription guards clean up only when scheduled. The process runtime eventually cancels them, but tests/embedders and graceful-drain guarantees do not.
- **Fix:** own critical `JoinHandle`s in a task supervisor, propagate stop into every source, await bounded cleanup, and abort only after a grace period.
- **Test:** shutdown with quiet sources, blocked publishers, and active subscriptions returns within a bound with no surviving tasks/registry entries.

## MDS-S06 — Align historical interval/fallback/window behavior and response headers with the documented contract

- **Severity/category:** suggestion · API correctness/interoperability
- **Status:** confirmed contract gaps.
- **Evidence:** `market_data_system/src/server.rs:416-455,685-743`; `market_data_system/src/history/tdengine.rs:229-267,481-515`; `market_data_system/src/history/query.rs:193-221`.
- **Scenario:** arbitrary `<ms>` intervals can pass parsing but return `503` when `tdengine_interval` does not support them; `/bars` does not fall back to 1m when 5m is empty; native windows start at the caller's exact timestamp rather than an interval boundary, so aligned stored rows can be missed. `/klines` omits documented revision/ETag/next headers.
- **Fix:** validate the supported set at the edge, implement range-aware fallback, define/enforce alignment for `/bars`, and add the documented cache/pagination headers.
- **Test:** table-driven API conformance for supported/unsupported intervals, old 1m-only stores, unaligned starts, and headers.

---

# TDengine schema and SQL review

This addendum reviews every history SQL construction/execution path (`history/tdengine.rs`, `state.rs`, `query.rs`, `rest.rs`, `spool.rs`, `runtime.rs`, `builder.rs`, the `/klines` and `/bars` handlers), the TDengine lab/HA manifests, the history renderer, and the schema/query contract in `docs/HISTORICAL_BARS.md`. It is a static review of the current working tree, including the concurrent remediation changes as context. **No live TDengine was available**: the gated integration target remains skipped, and engine-version behavior below is based on TDengine's documented 3.x semantics plus the checked-in 3.3.6.13 deployment target. No production code was changed.

New IDs in this section are **MDS-SQL01–MDS-SQL11**. Existing MDS IDs are cross-referenced rather than duplicated; the table after the new findings records SQL-specific refinements and the current status of in-progress fixes.

## New findings

### MDS-SQL01 — Rollups fabricate trade-id pairs by aggregating log and ordinal independently

- **Severity/category:** important · correctness/provenance
- **Status:** confirmed defect by code path; engine behavior is documented but not live-tested here.
- **Evidence:** `market_data_system/src/history/tdengine.rs:257-265` uses `MIN(first_log), MIN(first_ord), MAX(last_log), MAX(last_ord)`; `market_data_system/src/history/query.rs:62-80` repeats the same independent extrema in Rust; late-window re-derivation calls that Rust rollup at `market_data_system/src/history/runtime.rs:989-994`. The native API exposes these values as `f`/`L` at `market_data_system/src/history/query.rs:178-179`.
- **Scenario:** two children can have `(first_log=9, first_ord=100)` and `(first_log=10, first_ord=5)`. Independent minima produce `(9,5)`, which is not either child's trade ID. Independent maxima can likewise combine the log from one child with the ordinal from another. Out-of-order log positions are possible when late fills revise an older event-time window. `/bars?interval=30m` then publishes a nonexistent trade pair, and a revised 1m/5m row can carry a fabricated cursor.
- **Current mitigation:** OHLCV/COUNT aggregation is correct, and normal ordered feeds often make the independent extrema happen to agree. The unit test at `query.rs:402-414` asserts the current independent-max behavior rather than the provenance invariant.
- **Recommendation:** select the complete first/last child row (or encode the pair as one value) instead of independently reducing its components. At minimum use row-coherent `FIRST`/`LAST` semantics and enforce that both components are always NULL or both present. Apply the same rule to the Rust rollup.
- **Regression test:** roll up children with crossed log/ordinal ordering and assert `f`/`L` each exactly match a real child pair; repeat through `/bars` and late-window re-derivation.

### MDS-SQL02 — The production renderer cannot request the HA schema documented for TDengine

- **Severity/category:** important · deployment/schema correctness
- **Status:** confirmed configuration defect.
- **Evidence:** `k8s_control_plane/src/model.rs:999-1014` exposes only URL, read-only mode, database, seal lag and Lease prefix. `k8s_control_plane/src/render.rs:1546-1558` therefore emits no replica/vgroup/KEEP/auto-create flags. The binary defaults to `REPLICA 1`, `VGROUPS 1`, `KEEP 3650`, auto-create enabled (`market_data_system/src/main.rs:154-164,320-324`), and `ensure_schema` applies those values at `market_data_system/src/history/tdengine.rs:97-103`. This contradicts `k8s_control_plane/deploy/tdengine-ha.yaml:4-6`, which says the database is created with `--tdengine-replica 3`.
- **Scenario:** the first writer in the production profile creates `market_bars` with one replica and one vgroup. `IF NOT EXISTS` silently preserves that non-HA database after the three-dnode StatefulSet is installed, so history has no vgroup Raft redundancy and poor capacity distribution while the manifest claims `REPLICA 3`.
- **Current mitigation:** an operator can manually pre-create the database with the intended options. There is no rendered field, validation, schema check or migration job that enforces this, and auto-create remains the default.
- **Recommendation:** add `replica`, `vgroups`, `keepDays` and `autoCreate` to `MarketDataHistory`; render the corresponding flags; require `replica=3` in the production profile; and verify existing database precision/KEEP/replica/cache settings before serving. Keep DDL in a migration/job path for production.
- **Regression test:** render a production history service and assert the exact TDengine flags; pre-create a `REPLICA 1` database and assert startup refuses it under a `REPLICA 3` expectation.

### MDS-SQL03 — 5m rollup source selection is global and fails open on query errors

- **Severity/category:** important · correctness/availability
- **Status:** confirmed defect by code path.
- **Evidence:** `market_data_system/src/history/tdengine.rs:229-238` returns `false` both for an empty table and for every error. `/klines` uses that table-global boolean at `market_data_system/src/server.rs:450-462`; `/bars` selects 5m without any availability check at `server.rs:694-698`.
- **Scenario:** a partially migrated store has an old 5m row but recent data only in 1m. A recent 30m request chooses 5m, receives no relevant children, and densification fabricates flat bars despite valid 1m data. Separately, a timeout/permission/corruption error on the 5m probe is treated as “empty,” silently downgrading to 1m instead of returning `503`.
- **Current mitigation:** `/klines` falls back when the whole 5m subtable is empty, and 1m is normally materialized. Neither handles range coverage nor distinguishes an error from emptiness; `/bars` lacks even the global fallback (also noted under MDS-S06).
- **Recommendation:** make the probe return a tri-state `Result<bool>`, propagate errors, and choose the source per requested range/coverage. If neither source covers the range, return a typed incomplete-history response rather than synthesizing over known missing children.
- **Regression test:** seed only old 5m data plus recent 1m data and query the recent range; inject a 5m probe error and assert `503` with no silent 1m answer.

### MDS-SQL04 — Audit/gap rows can overwrite each other within one microsecond

- **Severity/category:** important · durability/audit integrity
- **Status:** confirmed schema risk under documented TDengine 3.x duplicate-timestamp semantics; occurrence probability was not measured without a live database.
- **Evidence:** the database is microsecond precision (`market_data_system/src/history/tdengine.rs:97-103`). `bar_state`, `bar_gaps` and `bar_revisions` use `NOW` as their sole row key (`state.rs:107-115,146-155,167-172`; schemas at `tdengine.rs:120-145`). TDengine 3.x replaces an existing row when the same subtable timestamp is inserted again.
- **Scenario:** concurrent live/REST gap notices, two revision intervals, or an open/close pair can receive the same microsecond timestamp. The later write replaces the earlier audit/gap row. A lost close can leave a gap apparently open; a lost open can hide a real hole; a revision audit can disappear while the revised bar remains.
- **Current mitigation:** revisions use a `COUNT(*)` pre-check and gaps are reduced by newest `(start,end)` notice, but there is no unique logical key, timestamp allocator or writer serialization across the live and REST tasks. The revision pre-check also has no secondary index on `(open_ts,rev,i)` and scans retained audit rows.
- **Recommendation:** allocate a monotonically increasing per-symbol audit timestamp under a lock/fence, or use a schema whose row key includes the logical audit identity. Nanosecond precision would reduce but not eliminate the race and requires a database migration. Ensure retries remain idempotent.
- **Regression test:** against real TDengine, insert two different gap/revision records with the same explicit microsecond timestamp and demonstrate the required behavior; add a concurrent live/REST test that preserves both notices.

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
- **Status:** risk confirmed by code and TDengine calendar-window semantics; not reproduced without a live non-UTC server.
- **Evidence:** `tdengine_interval` maps 1d/3d to `INTERVAL(1d)`/`INTERVAL(3d)` (`market_data_system/src/history/tdengine.rs:522-525`), while the API rejects non-UTC `timeZone` (`server.rs:436-445`) and the contract says UTC (`docs/HISTORICAL_BARS.md:693-705`). TDengine calendar-unit windows use the client/server timezone. The HA pod sets `TZ=UTC` (`k8s_control_plane/deploy/tdengine-ha.yaml:129-130`), but the lab `taos.cfg` leaves timezone commented (`k8s_control_plane/deploy/tdengine.yaml:110-114`) and startup never verifies it.
- **Scenario:** a non-UTC adapter/server produces local-midnight `_wstart` values. The Rust dense grid is aligned to fixed 24-hour UTC windows, so shifted rollup rows do not match `by_open`; the handler drops real aggregates and emits synthetic bars. TIMESTAMP decoding can also fail if the adapter returns a non-`Z` offset.
- **Current mitigation:** the production pod requests UTC, and only UTC is accepted from clients. The lab and an externally managed adapter are not checked, and the SQL uses calendar units rather than fixed durations.
- **Recommendation:** use `INTERVAL(24h)`/`INTERVAL(72h)` for UTC fixed-width requests, or verify/enforce UTC on both adapter and server and request UTC timestamp formatting explicitly. Reject startup on a timezone mismatch.
- **Regression test:** run the same 1d/3d query against UTC and UTC+8 TDengine configurations and assert identical `_wstart`/OHLCV results and parseable timestamps.

### MDS-SQL08 — Expired history is served as plausible synthetic bars instead of `410`

- **Severity/category:** important · correctness/API contract
- **Status:** confirmed defect by code path.
- **Evidence:** `keep_days` is used only in `CREATE DATABASE` (`market_data_system/src/history/tdengine.rs:97-103`). The `/klines` range/query/response path (`server.rs:470-555`) and `/bars` path (`server.rs:700-788`) never compare the request with a retention boundary, despite the documented `410` contract at `docs/HISTORICAL_BARS.md:1326-1328`.
- **Scenario:** a request older than KEEP finds no stored rows. With no earlier close, densification emits zero-priced flat bars (or carries an available prior close forward), making expired data look like a legitimate no-trade period. `/bars` cannot distinguish pre-listing emptiness from data that aged out.
- **Current mitigation:** TDengine enforces KEEP, and `bar_state.first_ts` exists, but the query path does not use either to classify the range. MDS-I01 can also make `first_ts` zero.
- **Recommendation:** verify the database KEEP at startup, compute the exact oldest retained boundary, and return `410` with `X-Bar-Retention-Days` for ranges wholly outside it. Use a trustworthy `first_ts` to distinguish pre-listing ranges. Define boundary behavior for ranges that straddle retention.
- **Regression test:** configure a short KEEP or mock verified retention metadata; query before the boundary and assert `410`, while a pre-listing range still returns the documented empty result.

### MDS-SQL09 — The documented pre-write DECIMAL range guard does not exist

- **Severity/category:** important · correctness/availability
- **Status:** confirmed defect by code path.
- **Evidence:** `decimal::to_sql` formats any `Fixed` without checking the `DECIMAL(38,18)` bound (`market_data_system/src/history/decimal.rs:20-27`). The bound check exists only in the read/REST parser (`decimal.rs:66-72`). `row_values` emits every value directly (`tdengine.rs:358-390`) and `upsert` performs no validation (`tdengine.rs:199-211`), contrary to `docs/HISTORICAL_BARS.md:1129-1132`.
- **Scenario:** a malformed feed/import or cumulative volume above `10^20` creates one poison row. TDengine rejects the statement; the runtime requeues it and retries (`runtime.rs:1065-1098`), so the poison row can repeatedly fail its interval batch and block later valid history. No `bar_decimal_rejected_total` is incremented.
- **Current mitigation:** TDengine returns a decimal-overflow error rather than silently rounding, retries are logged, and the pending map is capped. Those controls bound damage but do not isolate the bad row or implement the promised guard.
- **Recommendation:** validate every row before SQL construction, quarantine/reject the offending row with a gap and metric, and never include it in a batch with valid rows. Test the exact positive/negative `DECIMAL(38,18)` boundaries and aggregate overflow.
- **Regression test:** inject a 21-integer-digit price and an overflowing cumulative volume; assert a controlled row-level rejection/metric and that subsequent valid rows still persist.

### MDS-SQL10 — Open gap notices age out under the same KEEP as bars

- **Severity/category:** important · durability/observability
- **Status:** confirmed schema/contract mismatch; impact requires a gap older than KEEP.
- **Evidence:** KEEP is database-wide (`market_data_system/src/history/tdengine.rs:97-103`) and `bar_gaps` is an ordinary child table whose primary timestamp is the notice time (`tdengine.rs:127-131`; `state.rs:158-172`). `append_gap` only inserts; it never refreshes an open notice. The contract explicitly says a gap row must outlive KEEP (`docs/HISTORICAL_BARS.md:1050-1058,1229-1235`).
- **Scenario:** an ingestion hole remains unrepaired longer than the configured retention. Its notice is deleted even though it still describes missing data. Once gap-gated reads are enabled, the service can silently smooth the range; today it loses the diagnostic header as well.
- **Current mitigation:** using notice time instead of gap time delays expiry, and the default ten-year KEEP makes the window large. Neither guarantees the stated lifetime, and KEEP is configurable.
- **Recommendation:** store audit/gap state in a separate database with independent retention, or periodically refresh open notices while preserving their logical identity and close semantics. Add an operational check for open gaps approaching retention.
- **Regression test:** with a short KEEP and a controlled clock, leave a gap open past retention and assert it remains visible/query-blocking; verify closing it remains idempotent.

### MDS-SQL11 — Database identifier validation accepts names TDengine rejects

- **Severity/category:** suggestion · schema validation/operability
- **Status:** confirmed validation gap.
- **Evidence:** `valid_identifier` checks only lowercase/digits/underscore and length (`market_data_system/src/history/tdengine.rs:548-565`); `validate_history_symbol` mirrors it (`market_data_system/src/config.rs:33-46`). TDengine regular identifiers cannot start with a digit and reserved words require escaping. Symbol table names are prefixed, but the configurable database name is interpolated unquoted.
- **Scenario:** `--tdengine-database 123bars` passes local validation and fails at `CREATE DATABASE`; a reserved-word database name fails similarly. The error is delayed and the REST path/SQL identifier can disagree with operator intent.
- **Current mitigation:** unsafe characters and overlong names are rejected, and the binary checks post-sanitization symbol collisions (`main.rs:270-288`).
- **Recommendation:** require a leading ASCII letter/underscore for database identifiers and either reject reserved words or quote identifiers consistently. Keep the existing collision check.
- **Regression test:** table-driven validation for leading digits, reserved words, unsafe characters, maximum length and valid names; assert failure occurs before any HTTP/SQL call.

## SQL-specific cross-references and current-working-tree context

| Existing ID | SQL review result / refinement | Evidence and regression focus |
|---|---|---|
| **MDS-B03** | The working tree now rejects out-of-order builder rows and re-derives affected windows from the spool, so the original overwrite path is substantially mitigated. It is not fully closed: `inputs_cover_existing` proves only count plus first/last IDs, not identity of every middle fill; `blocked_windows` retains only the minimum blocked window per interval. | `builder.rs:108-125`; `runtime.rs:631-684,997-1017`. Test a same-count/same-endpoints spool with a substituted middle fill and multiple independently blocked windows. |
| **MDS-B04** | Per-interval persisted cursors, lagging-frontier gaps and dropped-row cursor blocking are now present, and the renderer now creates/mounts a 1 Gi RWX spool PVC. Remaining upgrade risk: startup initializes every persisted interval cursor solely from `bar_state` and does not clamp it to each `latest_bar`; an already-corrupted state cursor can therefore survive the fix. | `runtime.rs:157-195,872-882,1065-1109`; `render.rs:1455-1469,1574-1581,1647-1653`. Seed state ahead of actual rows, restart with an empty spool, and assert reconciliation rewinds safely. |
| **MDS-I01** | Still present: state/gap timestamp accessors accept only JSON numbers. SQL-specific addition: `open` is decoded by `i64_at`, but taosAdapter maps BOOL to JSON `true`/`false`, so `Value::Bool` becomes zero and every gap appears closed even after timestamps are fixed. | `state.rs:51-56,186-195`; official taosAdapter type mapping. Mock ISO timestamps **and** `open:true`; fail closed on unknown types. |
| **MDS-I02** | Still present: `seal_due(now_us())`, the one-second wall-clock tick, and `/klines` wall-clock watermark remain. SQL state carries event time but is not the sealing authority. | `builder.rs:169-171`; `runtime.rs:290-294`; `server.rs:463-467`. Stop the feed, advance the clock, and assert no seal/final header advances. |
| **MDS-I03** | Still present and SQL-amplified: `/bars` does not clamp its SQL range, `load_gaps` scans the entire append-only table, each request performs several serial store calls, and `sql()` buffers an unbounded response body under a fixed 10 s timeout. `batch_rows` is only a flush threshold; after an outage `flush_one` can send the whole pending map (up to 10,000 rows) in one statement. | `server.rs:583-595,700-788`; `tdengine.rs:40-44,68-80,176-182`; `runtime.rs:1060-1065`. Bound gap SQL by overlap, paginate, cap bytes/rows, chunk writes at `batch_rows` with per-chunk cursor progress, and parallelize only independent reads. |
| **MDS-I04** | `bars_since` is correctly time-bounded and limited, but `repair_floor_seq` is still hardcoded to zero in every checkpoint. The SQL repair contract therefore rejects only `since=0`. | `runtime.rs:872-882`; `tdengine.rs:291-309`. Compute/persist the floor and test the `410` boundary. |
| **MDS-I05** | False gap detection from trade-log adjacency remains. The implemented `bar_gaps` schema also omits the documented interval/reason/detail fields, so a 1s hole is reported identically to a 5m hole and cannot be repaired precisely. | `runtime.rs:473-481`; `tdengine.rs:127-131`; `docs/HISTORICAL_BARS.md:1050-1058`. Use a contiguous event/status watermark and interval-scoped gap keys. |
| **MDS-I06** | Still unfenced at the SQL boundary: `INSERT` is last-write-wins and carries no Lease epoch. A stale writer can overwrite a newer aggregate after its ownership flag was checked. | `lease.rs:395-429`; `runtime.rs:299-317`; `tdengine.rs:196-211`. Persist/check a fencing epoch or enforce one fenced writer. |
| **MDS-I07** | Unchanged: `backfill` returns only a row count after the 64-page cap, and `spawn` advances `last_end` to `to_us` whenever no error/throttle was reported. | `rest.rs:273-319,424-425`. Return `complete/reached_end` and resume at the first unprocessed boundary. |
| **MDS-I08** | Unchanged: existing-row read and missing-row upsert are not atomic, and a failed closing `append_gap` is not retried when the next poll sees the bar as already present. | `rest.rs:285-297,322-344`. Serialize/fence REST and live writes and make gap closure independently idempotent. |
| **MDS-I19** | The rendered ephemeral/unbounded spool portion is addressed in the current working tree: a 1 Gi RWX PVC is created and mounted at `/tmp`, with render tests. Remaining spool findings still apply: range replay reads whole day files with `read_to_string`, and a torn final line still fails the whole replay. | `render.rs:1455-1469,1574-1581,1647-1653,3980-4033`; `spool.rs:121-165`. Stream/index range reads and truncate a torn tail. |
| **MDS-I20** | Still present: `auto_create=false` skips only `CREATE DATABASE`; it still executes all STABLE/TABLE DDL and inserts `bar_meta`. No code reads `schema_version`, verifies precision/KEEP/replica, or performs a migration. Read-only startup skips `ensure_schema` entirely. | `tdengine.rs:87-168`; `server.rs:147-171`; `docs/HISTORICAL_BARS.md:453-460,1274-1280`. Add a read-only compatibility gate and reject null/wrong-type required row fields instead of defaulting them. |
| **MDS-I21** | Still present: the CRD/renderer cannot supply Secret-backed TDengine credentials or TLS settings, and the HA manifest's documented `spec.history.credentials` field does not exist. | `model.rs:999-1014`; `render.rs:1546-1558`; `tdengine-ha.yaml:8-14`. Render Secret refs/env and enforce verified TLS outside the lab. |
| **MDS-I22** | Still present in both directions: rendered market-data pods lack `matching.io/role: market-data`, so HA ingress does not select them; the market-data egress rule selects `app: tdengine`, while HA pods carry only `app.kubernetes.io/name: tdengine-ha`. | `render.rs:1314-1334,1947`; `tdengine-ha.yaml:86-90,192-223`. Add one shared label contract and a combined policy test; remove unnecessary native-port access. |
| **MDS-S01** | Still applicable: both reqwest clients follow redirects by default and accept operator-controlled schemes/hosts. SQL values/identifiers are otherwise constrained, and errors include only the SQL statement, not HTTP credentials. | `tdengine.rs:40-80`; `rest.rs:142-251`. Disable or revalidate redirects and require HTTPS outside explicit lab mode. |
| **MDS-S06** | SQL boundary refinements: `/bars` end-only ranges subtract `width*limit` but the dense loop treats `end` as inclusive, so the requested end window is omitted; `includeOpen=false` only clamps the end and can still return an `x=false` window; `/bars` neither aligns starts nor performs the 5m fallback used by `/klines`. | `server.rs:694-738`; `query.rs:193-219`. Define inclusive/exclusive semantics, use `limit-1` for an inclusive end, filter by `close<=sealed_through`, and align/expand SQL to enclosing windows. |

## What is already correct in the SQL/schema path

- **Identifier and literal handling is conservative:** symbols/database names pass through one sanitizer, the binary rejects post-sanitization symbol collisions, table names are prefixed, dynamic string values are escaped, and no request parameter becomes a SQL identifier (`config.rs:20-47`; `main.rs:270-288`; `tdengine.rs:535-565`; `state.rs:32-49`).
- **Exact-decimal storage/readback is sound for in-range values:** bars use `DECIMAL(38,18)`, writes emit canonical scale-18 text, reads cast every decimal/aggregate to `VARCHAR`, and parsing avoids `f64`/`rust_decimal` (`tdengine.rs:107-118,257-265,353-431`; `decimal.rs:16-73`). MDS-SQL09 concerns the missing pre-write range guard, not lossy decoding.
- **Raw range queries use the right half-open convention and ordering:** `ts >= from AND ts < to`, explicit `ORDER BY ts`, and reverse `LIMIT 1` for previous/latest lookups (`tdengine.rs:214-227,270-288,311-337`). Each symbol has its own child table, so tag cardinality and time-range scans are bounded by the configured symbol catalogue.
- **Writes are grouped per subtable:** one `INSERT` targets one `(symbol,interval)` table, pending rows are keyed by unique window timestamp, and TDengine 3.x duplicate-timestamp replacement makes identical retries value-idempotent (`tdengine.rs:196-211`; `runtime.rs:441-446`). MDS-SQL05 is an acknowledgement-validation gap, not a flaw in that retry shape.
- **Sparse storage and dense serving are separated correctly:** empty windows are not stored, rollups fold only traded children, and previous-close carry-forward happens after the SQL read (`query.rs:38-86,88-137,193-221`). Known-gap and provenance defects above should be fixed without changing that storage model.
- **Repair SQL is bounded:** `bars_since` has both a time range and a SQL `LIMIT`, rather than scanning all retained rows by `seq` (`tdengine.rs:291-309`). The missing repair floor is MDS-I04.
- **No production `ALTER`, `DELETE` or arbitrary-SQL endpoint exists.** Schema setup is `IF NOT EXISTS`; `DROP DATABASE` is a test/isolation helper (`tdengine.rs:171-194`). `bar_imports` currently has DDL only—the archive importer/reconciler is explicitly deferred, so restore/import idempotency is not an implemented path to approve.

## Operational unknowns and required live acceptance

- Real TDengine 3.3.6.13 must validate the exact DDL, BOOL/TIMESTAMP REST encoding, duplicate-`NOW` behavior, statement atomicity, DECIMAL overflow errors, `REPLICA 3`/VGROUP placement, and non-UTC `INTERVAL` behavior. The existing integration test silently skips without `TDENGINE_URL` (`tests/history.rs:90-95`).
- The HA manifest does not include the lab's IPv4 bridge or adapter-port workaround. Whether the pinned image's adapter is reachable through the IPv4 ClusterIP in that profile is unverified; test it before treating the HA overlay as deployable (`tdengine.yaml:526-575` versus `tdengine-ha.yaml:116-158`).
- Restore/import behavior cannot be audited beyond the unused `bar_imports` DDL. Add a real import/restore idempotency suite when that phase is implemented.
- The working tree changed during this review. Evidence line numbers above refer to the files as read for this addendum; rerun the focused tests and `git diff --check` after concurrent remediation lands.

## SQL remediation priority

1. **Before relying on durable history:** MDS-SQL09 (poison-row isolation). MDS-SQL05 and the MDS-B04 upgrade-reconciliation case are remediated in the working tree.
2. **Before production HA:** MDS-SQL02 (rendered/verified replica and storage policy), MDS-SQL07 (UTC window contract), and the MDS-I21/I22 credential/network fixes.
3. **Before serving authoritative native history:** MDS-SQL01, MDS-SQL03, MDS-SQL08 and the MDS-I01/I04/I05/S06 query-contract refinements.
4. **Before long-running deployment:** MDS-SQL06 and MDS-SQL10 (bounded state/audit lifecycle), then MDS-SQL04 and MDS-SQL11.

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

1. **MDS-I01/I02:** parse TIMESTAMP values correctly and seal/finalize only from event-time watermarks.
2. **MDS-SQL09:** isolate out-of-range DECIMAL rows before they can repeatedly block valid history batches.

MDS-B01–B04 and MDS-SQL05 are remediated in the working tree and retained in history above.

## P1 — before exposing the configured 4,096-connection tier

1. **MDS-I09/I10/I11/I12/I14/I15:** atomic admission, Origin/Host policy, all-frame control handling, write deadlines, guaranteed `1013`, global subscription/request budgets, and snapshot debounce.
2. **MDS-I06/I07/I08/I19/I20/I21/I22/I23:** fenced single-writer history, correct REST pagination/merge/gap closure, durable bounded spool, real schema verification, Secret/TLS wiring, and production policy compatibility.
3. **MDS-I17/I18/I24:** semantic feed validation, decode/loss metrics, and critical-task supervision/probes.
4. **MDS-I25:** authenticated/mTLS NATS configuration for any non-lab Profile N deployment.

## P2 — capacity, operability, and assurance

1. **MDS-I13/I16/I26:** delayed latest-value flush, remove per-client copies/long lock holds, and add byte-based/global memory admission with measured sizing.
2. **MDS-I04/I05/I27:** complete the `seq`/`rev`/repair-floor contract, fail closed on gaps, and add security/failure tests plus saturation metrics.
3. **MDS-S01–S06:** URL/redirect hardening, supply-chain pins/scans/SBOM, archive durability, task lifecycle, trade-ID bounds, and API conformance.

---

## Explicit unknowns / limits of this audit

- No thousands-of-connections stress run was performed by this audit. The separate `ws_fanout` report measured 2,048 one-stream loopback clients successfully, but not the configured 4,096-connection/1,024-stream aggregate or large/combined-frame byte budget. MDS-I12/I26 are code-backed capacity risks, not claims that the measured 2,048-client run failed.
- No live TDengine was available, so the gated integration test did not execute. Mock runtime probes confirmed timestamp parsing and query behavior; a real 3.3.6 integration pass is still required.
- Multi-host Aeron/NATS failover, private-CA TLS, gateway Origin/auth/rate-limit behavior, and production CNI DNAT semantics were not available on this host. They remain deployment acceptance items.
- `cargo audit` was unavailable; dependency advisory status is unknown. No unsafe code was found in `market_data_system/src/` itself; optional native Aeron code is dependency/FFI surface.
