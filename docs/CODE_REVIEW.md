# Open Code Review — whole codebase (outstanding findings)

- **Date:** 2026-11-25
- **Mode:** delegation (host agent's model; OCR CLI v1.14.3)
- **Scope:** range `41da9624ab9e7a941dc310a65a9c6a2ab70a627b` (root commit) → `HEAD`
- **Rules:** default only; no custom rule set configured
- **Method:** `ocr delegate preview` / `ocr delegate rule`, diffs read with plain
  `git --no-pager diff --no-ext-diff --no-textconv --no-color`; no `ocr review` or
  `--analysis` was used. Findings were spot-checked against the current source.
- **Status:** findings that have been fixed have been removed from this report. The remaining
  items are either deferred design-level hardening (tracked as P1 in `TODO.md`) or
  documentation-only follow-ups.
- **Latest addendum:** Part III (2026-12-04) reviews the #19 WebSocket/history read-path change.
  No blocking findings remain.

## Coverage (original review)

| Metric | Value |
|---|---:|
| Reviewable files | 205 |
| Reviewed | 191 |
| Skipped (with reason) | 14 |
| Files accounted for | 205 / 205 (100%) |
| Original findings | 43 |
| Outstanding findings | 2 |

Skipped files and reasons:

- Generated artifacts with no reviewable logic: `docs/historical-bars-tdengine.html`,
  `docs/kubernetes-console-architecture.html`, `docs/matchengine-raft-architecture.html`,
  `docs/matchengine-raft-thread-model.html`, `k8s_control_plane/static/index.html`,
  `LICENSE`, `.dockerignore`, `k8s_control_plane/.dockerignore`, `match_engine/.dockerignore`,
  `match_engine/LICENSE`, `trading_terminal/.dockerignore`.
- Vendored/static assets: `market_data_system/web/app.css`,
  `market_data_system/web/lightweight-charts.js` (TradingView Lightweight Charts v5.3.0,
  Apache-2.0), `order_system/web/app.css`.

Every reviewed path is an addition in this range (the range is the project's initial
implementation), so there is no per-file before/after workflow change to report.

## Remaining findings

| Path | Issue | Category |
|---|---|---|
| `k8s_control_plane/deploy/prometheus/grafana.yaml` | Hard-coded `admin`/`admin` credentials on an Ingress-exposed Grafana with no TLS/auth. The Prometheus lifecycle endpoint was removed in the fix pass; this item still needs Secret-backed credentials and gateway auth/TLS (lab-scoped, but the production overlay includes the stack). | security |
| `k8s_control_plane/deploy/tdengine-ingress.yaml` | Plaintext REST with default `root:taosdata` and no NetworkPolicy of its own. Lab-only by documentation; the production overlay must not reuse it. | security |

## Verification notes

Spot-checked directly against source before finalizing: the backup uninstall patch indices,
fuzz snapshot version, symbol validators, duplicate-name inserts, console event-button wiring,
terminal leverage handling, and TDengine HA `TAOS_FQDN`. Suspected issues that were checked and
ruled out include the market-data driver flags, replay response text,
`check-30m-rollup.py`'s Decimal comparison, `orbstack-cluster.sh`'s dual-fsync check,
`RaftThread::spawn`'s `started_rx.await`, event long-poll wakeups, WAL recovery framing and
gRPC stream/snapshot lifecycle. The `order_system` depth finding was also ruled out: the engine
stores the visible tranche in `Order.volume` and the iceberg reserve in `hidden_volume`, and
`OrderBook::depth()` sums `Order.volume`, so subtracting the reserve would double-subtract.

---

# Part II — Performance and security review (outstanding findings)

- **Date:** 2026-11-25
- **Method:** targeted source/manifest audit on top of Part I. A delegated security pass
  covered `match_engine`, `market_data_system`, `order_system`, `k8s_control_plane`,
  `trading_terminal`, `deploy/`, scripts and CI; its findings were re-checked against source.
  Performance findings were verified directly against source and existing benchmark evidence.
- **Dependency check:** `npm audit --package-lock-only --omit=dev` in `trading_terminal/`
  reports **0 vulnerabilities**. `cargo audit` is not installed in this environment, so no
  Rust advisory scan was run (lockfile versions were inspected for obviously stale pins).
- **Status:** fixed findings have been removed; only open items remain.

## Summary

| Dimension | Original findings | Outstanding | Fixed/removed |
|---|---:|---:|---:|
| Performance | 10 | 3 | 7 |
| Security | 23 | 19 | 4 |

"Critical/High" security findings assume the manifests are deployed **as shipped**, with
`ingress-nginx` publishing the `*.match-eu-1.example` hosts and no authenticating gateway.
`TODO.md` P1 #1 explicitly records TLS/auth as outstanding production work; these are known,
unmitigated gaps, not new bypasses. Findings marked *lab-only* are not in the production
overlay unless noted otherwise.

## Remaining performance findings

### Low

- **`market_data_system/src/session.rs`** — combined-mode framing allocates one contiguous
  envelope per subscriber (`wrap`), which WebSocket text framing requires; the former extra
  `to_vec`/`String` copy in the writer is gone (frames are written as `ByteString` over the shared
  `Bytes`). Existing `ws_fanout` numbers (110–186k frames/s) show the remaining envelope is an
  optimization, not a blocker.
- **`k8s_control_plane/src/api.rs:55-125`** — `store.snapshot()` clones the catalog per request
  and `render_*` rebuilds full manifest lists for detail views; fine at current scale, but not
  O(1) in CR count.
- **`market_data_system/src/feed.rs:763-767`** — `bar_quote.retain` scans the accumulator on
  every fill batch; bounded to two windows per interval, so this is minor.

### Checked and sound (performance)

WAL batching and the default no-fsync production profile, snapshot encode outside the
state-machine lock, inline `SmallVec` apply buffers, bounded event window/market-data queues,
bar history at 1,000 entries and terminal trades at 60, depth capped at 200 levels, TDengine
writes batched 200 rows/insert with time-bounded `SELECT` and `CAST(... AS VARCHAR)` reads,
`limit` capped at 1,000 for `/klines`, bounded WebSocket queues with slow-consumer close, and
the `ws_fanout`/`read_e2e`/`apply_path` baselines in `docs/PERFORMANCE.md`. No benchmark was
run as part of this pass; numbers quoted are from the existing documentation.

## Remaining security findings

### Critical as shipped — known P1 gap

**S1 · `k8s_control_plane/src/api.rs:55-125,314-397,1370-1387,1555-1590`;
`provision.rs:279-321`; `validate.rs:791-798`; `deploy/web-ingress.yaml:1-30` —
unauthenticated manager API.**
No auth/authz/CSRF/rate-limit layer exists on any route, including `create_shard`,
`upgrade_shard`, `create_order_system`, `create_market_data_service` and `upsert_bundle`.
`upgrade_shard` accepts any non-empty image and only *warns* when it is not digest-pinned; the
operator server-side-applies that image. The manager is published in plaintext on
`console.match-eu-1.example` and its ServiceAccount can write every `matching.io` CR and delete
PVCs. Anyone who can reach that host can change desired state, deploy an arbitrary image, drop
shards and read audit/manifest data — a cluster-compromise path. The repo documents this as
demo-only (`web-ingress.yaml` header, `TODO.md` P1 #1), so this blocks production rather than
being an unknown bypass. Fix: OIDC/mTLS + authorization and CSRF tokens, an image allow-list
with digest/signature enforcement, per-action approval for destructive operations, and a
narrower ServiceAccount.

### High

**S2 · `match_engine/src/network/console.rs:509-886,1013-1026`;
`k8s_control_plane/src/api.rs:744-772`; `deploy/web-ingress.yaml:20-31` — engine console
actions are unauthenticated and re-exported publicly.** The five actions require only the
presence of `X-Console-Action` and an `Origin` match *if* `Origin` is present; `curl` supplies
both. The manager proxy explicitly allow-lists those action paths, so a remote caller can
force elections, snapshots, log purges and disable `tick`/`heartbeat` on a follower — an
availability/control-integrity issue. Purge is capped at the snapshot index, so this is not
direct log loss. Fix: authenticate the console, remove the action proxy from the public host,
and verify a nonce/token value rather than header presence.

**S3 · `match_engine/src/network/management.rs:76-150`; `grpc/server.rs:195-345`;
`src/lib.rs:764-780` — Raft/admin endpoints have no authentication.** `/init`, `/add-learner`
and `/change-membership` accept arbitrary voter addresses from any pod admitted by the
rendered NetworkPolicy; gRPC has no TLS/interceptor. This is internal-by-design, but the
rendered policy trusts every pod in the namespace and the `match-engine` pods of the whole
cell. Fix: mTLS/shared secret on both listeners, bootstrap-only membership endpoints, and
per-peer limits. (The unlimited snapshot-stream staging issue was fixed with a concurrency cap.)

**S4 · `k8s_control_plane/src/render.rs:1521-1531`; `market_data_system/src/main.rs:142-145`;
`deploy/tdengine-ingress.yaml` — historical store uses default `root`/`taosdata` over plaintext
HTTP.** `MarketDataHistory` has only `url`, `database` and `seal_lag_ms`; the renderer emits no
user/password or `secretKeyRef`, so the service falls back to the defaults and sends HTTP
Basic to `taosAdapter`. The lab REST Ingress publishes that API explicitly with default
credentials, and the production overlay reuses the same renderer. Fix: Secret-backed DSN
credentials, TLS to `taosAdapter`, remove the REST Ingress outside the lab, and a TDengine
NetworkPolicy. (`docs/HISTORICAL_BARS.md` already lists Secret-backed DSN as P1.)

**S5 · `order_system/src/api.rs:168-256`; `render.rs:2416-2449` — unauthenticated order
entry and symbol configuration.** `/demo/api/orders`, `/orders/cancel`, `/orders/amend` and
`/symbol` rely on `X-Demo-Action` + optional Origin only; `user_id` is caller-supplied, so any
caller can trade as any user and, before the first accepted order locks it, set symbol
precision/fees/STP. Demo by design, but the production overlay uses the same renderer and the
terminal proxies `/demo/api/*` same-origin. Fix: authenticate the desk, bind `user_id` to the
session, require TLS, and gate `ConfigureSymbol` behind an admin credential.

### Medium

| # | Issue | Evidence / fix |
|---|---|---|
| S7 | Lab observability Grafana default credentials | `prometheus/grafana.yaml:38-41` sets `GF_SECURITY_ADMIN_PASSWORD=admin` on an unauthenticated plaintext Ingress. The `--web.enable-lifecycle` flag in `prometheus.yaml` was removed in the fix pass. Generate a Secret and add auth/TLS or exclude Grafana from the production overlay. |
| S9 | Supply-chain pinning | Actions are tag-pinned (`actions/checkout@v5`, `dtolnay/rust-toolchain@stable`, `Swatinem/rust-cache@v2`) and Dockerfiles use mutable base tags. Pin to SHAs/digests and add `permissions: contents: read` (only `fuzz.yml` sets it today). No `pull_request_target`, no untrusted event interpolation, no CI secrets — good. |
| S10 | Namespace Pod Security / default-deny | Only `match-control` has PSA labels (`manager.yaml:15-18`); `match-eu-1` does not. Rendered per-shard policies exist, but lab TDengine has no NetworkPolicy and `loki.yaml:237-241` uses a lab `hostPath`. Production overlay enforces `restricted` only in `match-control`. Label workload namespaces restricted and add default-deny + a TDengine policy. |
| S12 | WebSocket amplification | Defaults are 256 connections and 1,024 streams per terminal connection, bounded by a process-wide 16,384-receiver budget. One client can still consume that global budget (or a large share of it) and deny other clients; per-IP quotas and a lower terminal `max_streams` are still missing. |
| S13 | Unauthenticated read surfaces | `GET /api/v1/{audit,catalog,backup-status,images}` and `/shards/{name}/manifests` expose topology, images and operator actions; part of S1's exposure. Fix with the same auth layer. |
| S14 | History DSN credentials in CRD | `MarketDataHistory.url` is a plain string rendered into `--tdengine-url`; if it embeds `user:password`, the secret is readable by every CR reader and lands in bundled catalogs/backups. Known P1 ("Secret-backed DSN"). Move credentials to a Secret ref. |
| S15 | Overbroad RBAC | `prometheus/bridge.yaml:19-25` uses a ClusterRole for services/endpoints/pods though it scrapes one namespace; `rbac.yaml` lets `match-backup` create pods cluster-wide (needed for checksum jobs but over-scoped). Prefer namespace Roles and restrict pod creation to the target namespace. |

### Low

- **CSRF guards are presence checks, not tokens** (`console.rs:1013-1026`, `order_system/src/api.rs:257-273`); browser CSRF is blocked today only because the non-simple header triggers preflight and no CORS is configured. Use nonce values plus real auth.
- **`client_order_id` dedupe** is a fixed 262,144-entry map; an unauthenticated writer can evict legitimate retry keys, defeating exactly-once retries.
- **Internal error strings** are returned on 500 from `/write`, `/init`, `/add-learner` and `/change-membership`; use correlation IDs.
- **`match_engine/docker/linux.Dockerfile:36`** runs as root and installs iptables (lab partition tool only); keep it out of production images.
- **ingress-nginx ClusterRole** can read Secrets cluster-wide (standard controller RBAC; no TLS Secrets today).
- **`/events` long-poll** has no admission gate; many concurrent polls consume tasks/memory.
- **Manager GUI** emits no CSP/security headers, though it consistently HTML-escapes catalog values (`static/index.html:692`); add the same headers used by the engine/desk consoles.

### Checked and sound (security)

TDengine SQL values/identifiers are validated and typed (no request string interpolation),
`valid_identifier` rejects `/`/`..`/quotes; backup bundle paths reject traversal and drills use
HMAC-SHA256 with a minimum key length; archive/replay paths use the validated symbol charset;
the console proxy allow-lists paths and rejects dot segments; body caps (engine 1 MiB, BFF 1 MiB,
axum default 2 MiB plus the new explicit console-proxy cap), `client_order_id`/read-key
validation, event page and batch caps, write admission, gRPC 64 MiB / snapshot 256 MiB with
CRC+postcard validation and a four-stream staging cap, and WS stream/connection caps are all
present. Engine, market-data, order, manager and operator images run non-root with dropped
capabilities, read-only root filesystems and seccomp RuntimeDefault; no `privileged`,
`hostNetwork` or `cluster-admin` in `deploy/`; production images are digest-pinned. Real secrets
and generated patches are gitignored, examples are placeholders, and no GitHub tokens/private
keys were found. React and the static consoles use escaping/CSP, and there is no CORS layer.
`npm audit` is clean; no Rust advisory scan was available.

The Part I/II fixes remain applied in the working tree and were verified with all crate tests,
Clippy/fmt, the terminal build and a Kustomize build; no commit was made for that pass.

---

# Part III — Review of the #19 WebSocket/history read-path change (2026-12-04)

- **Scope:** the uncommitted #19 change in `market_data_system` (`session.rs`,
  `history/catalog.rs`, `history/query.rs`, `server.rs`, tests and docs).
- **Method:** full diff read; async/locking, timer, budget, error-path and SQL-semantics review;
  `cargo test` (103 lib + 32 history + 30 WebSocket tests), `cargo clippy --all-targets -- -D
  warnings`, `cargo fmt --all -- --check`, a 16-client/400-update `ws_fanout` terminal-mode smoke
  run, and a second independent review pass.
- **Verdict:** no blocking findings remain for the #19 scope. Two important regressions and two
  low defects were found during review and fixed; six low trade-offs are accepted and documented
  below. A follow-up (#19a) then closed R6, R7, R8 and R10 and added the missing timing coverage;
  see **Follow-up after #19a**.

## Fixed during this review

**R1 (important) · Pipelined `/klines` and `/bars` could exceed the history query admission bound.**
The existing semaphore admitted at most `--max-history-queries` *handlers*, and each handler used to
have at most one SQL query in flight. After pipelining, one handler can have up to four probes in
flight (`bar_state` + source, gaps + range source + retention, page + previous close), so the
documented "at most N concurrent TDengine queries" guarantee no longer held. Fixed by adding a
second `history_query_slots` semaphore and wrapping every read-query future — including
`HistoryCatalog` probes, `read_state` (whose legacy fallback can issue two sequential statements
under one slot), and the two range-source reads — in `with_query_slot`. Read-query concurrency is
now bounded by the same setting; `history::tests::query_slots_bound_pipelined_queries` proves one
slot per helper call, and all history and WebSocket tests pass with the gate.

**R2 (important) · Default-range `last_ts` was served from the 500 ms source cache.**
`HistoryCatalog::last_ts` reused the cached newest row, so a default-range (no `startTime`/`endTime`)
`/klines` or `/bars` request could anchor on the previous window for up to 500 ms after a new bar
was written, while `X-Bar-Sealed-Through` was already fresh. That could omit the newest bar from a
"most recent N" page. Fixed: `last_ts` is now a fresh, query-gated one-column point lookup; the
500 ms/50 ms newest-row cache is used only for rollup-source selection.
`default_range_last_ts_is_fresh_after_the_source_cache_is_warm` warms the cache, inserts a newer 1m
bar, and asserts the immediately following default-range page includes it.

**R3 (low) · Explicit-range requests probed the global rollup source and discarded it.** `/klines`
and `/bars` now skip `global_rollup_source` when a start/end range is present, because
`range_rollup_source` selects the source for that page.
`rollup_range_probe_errors_return_503_instead_of_falling_back` asserts the global newest-bar query
is absent.

**R4 (low) · Empty newest-bar results used the positive 500 ms TTL.** On a new symbol,
`/klines`/`/bars` could keep returning an empty page for 500 ms after the first bar appeared. Empty
results now use a 50 ms TTL while hits keep 500 ms;
`catalog_empty_latest_expires_before_the_positive_ttl` covers the transition, and the per-key lock
still coalesces a burst.

## Accepted low trade-offs

**R5 · Verified `KEEP` is cached for 60 s.** If an operator changes KEEP, `/klines` can classify a
range against the previous boundary for up to 60 s: a newly expired range may return empty/dense
instead of `410`, or a still-retained range may return `410` after an increase. KEEP is a
migration-time setting, so this is accepted; the alternative is a retention query per request.

**R6 (closed in follow-up) · Cold-cache retention is not single-flight.** Two concurrent cold
requests can each issue the retention query. Per-key single-flight is intentionally limited to
newest-bar probes; holding a lock or a query slot across a slow/failed retention query would
serialize error paths. The query gate still bounds total concurrency.

**R7 (closed in follow-up) · Pipelined joins wait for all siblings.** If one probe fails fast while
another is slow, the error is returned only after the slow probe finishes (bounded by the 10 s
TDengine client timeout). The normal path and the all-slow worst case improve; per-failure
cancellation was not added because it would make error and log attribution nondeterministic.

**R8 (closed in follow-up) · Held latest values are outside the queue-byte counters.** A pending
latest frame is not reserved against `QueueBudget` until it is emitted, so
`queue_bytes`/`queue_peak` do not include held bytes. The held set is one frame per latest-value
subscription, bounded by the 16,384-receiver budget and the per-connection stream cap, and the
payload is the shared broadcast `Bytes`; this is a metrics/admission gap rather than unbounded
growth. Counting it would require transferring a reservation across replacement and flush;
deferred.

**R9 · `terminal_conflated`/`terminal_throttled` now mean deferred, not dropped.** Both counters
increment when a latest value is held, and the value is later delivered. Dashboards that read them
as loss counters will overstate drops. The README documents the new meaning; renaming them is a
future metrics break.

**R10 (closed in follow-up) · A held frame can race an `UNSUBSCRIBE` acknowledgement.** `Remove` is
queued through the forwarder while the control ack is sent directly, so a pending frame due at the
same instant can arrive after the ack. A full `ForwardCommand` queue can also leave a removed
subscription alive until the session closes (pre-existing). Both are narrow; clients should
tolerate in-flight frames.

These accepted items and the remaining test gaps were tracked as **#19a** in `TODO.md`; they are
closed by the follow-up below and recorded in its History.

## Follow-up after #19a (2026-12-04)

**R6 closed · cold retention probes are single-flight.** `HistoryCatalog::retention` now holds its
cache mutex across a cold probe and re-checks inside the lock. Concurrent readers share one
`information_schema` query (and one query-admission slot); errors are still never cached, and the
10 s TDengine timeout bounds a stuck probe.
`catalog_single_flights_a_cold_retention_probe` runs eight concurrent calls against a cold catalog
and asserts one KEEP statement.

**R7 closed · pipelined page joins cancel a failed sibling.** The `/klines` page query and
previous-close carry-in now use `tokio::try_join!`; an early failure drops the other future and
returns `503` immediately instead of waiting for a slow sibling up to the client timeout. The
error log records which probe failed.

**R8 closed · held latest values are counted in the queue budget.** A `PendingValue` reserves its
payload bytes against the connection `QueueBudget` when held, releases the old reservation before
replacing it, and transfers the reservation to `emit_frame` when flushed (only the combined-frame
wrapper is newly reserved). `SubMeta` owns the budget handle and releases on drop, so removal,
replacement and forward-task abort all return the bytes. `queue_bytes`/`queue_bytes_peak` therefore
include a held final value; the one exception is a value held when the queue is already at its byte
ceiling, where final-value correctness wins and the (shared, not copied) payload stays unaccounted.
The unsubscribe regression below and `a_superseded_held_value_returns_its_queue_reservation` cover
the accounting.

**R9 accepted · deferred-vs-dropped metric names.** `terminal_conflated` and `terminal_throttled`
keep their names to avoid a metrics break; their field docs and the README now state that they
count deferrals, and the held value is always delivered.

**R10 closed · unsubscribe is ordered before its acknowledgement.** `ForwardCommand::Remove` carries
a one-shot acknowledgement; the forwarder drops the receiver and any held value before replying, and
the control result is sent only after that. Queueing a removal is still bounded (1 s send + 1 s ack)
so a wedged forwarder cannot stall control handling. A frame that was already accepted by the
outbound queue before the removal can still arrive after the ack; that is normal in-flight delivery,
and clients should tolerate it. A full command queue now retries the removal with a bounded async
send instead of dropping the `try_send`; if the bound expires, session close still releases the
subscription, so the gap is limited to a closing connection.
`terminal_unsubscribe_releases_a_held_value_before_the_ack` holds a value at a 1 s conflation
deadline, unsubscribes, asserts no frame arrives after the ack, and checks `queue_bytes` and
`streams` return to zero.

The conflation regression now sends both updates before reading the first frame, so it no longer
depends on the test parsing one frame inside the 1 s window. The remaining decision from #19a is
R5 (60 s KEEP TTL), retained because KEEP is an operator migration setting. Final verification:
`cargo test` (104 lib + 33 history + 33 WebSocket), Clippy and fmt pass.

## Test adjustments

The catalog test was split: a deterministic `with_ttl` test now proves a newest-bar cache hit, while
the integration test keeps only the coalescing and retention assertions that do not depend on
finishing inside the 500 ms TTL. The default-range freshness regression has its own test. The
#19a follow-up added the unsubscribe-with-pending timing test and the superseded-held-value
accounting test, and removed the 1 s read gap from the conflation test by sending both updates
before reading either frame. Cold retention single-flight has its own concurrency test.

## Report refresh

Part II's **S12** was re-checked against the current configuration and updated: the process-wide
16,384-receiver budget replaces the old 262k-receiver figure, but the one-client amplification
finding remains (no per-IP quota; 1,024 terminal streams per connection). No other Part I/II item
was re-scoped by the #19 diff.

## Checked and sound

- **Pending latest-value state:** one slot per subscription; a newer value replaces the payload but
  keeps the earliest deadline; a monotonic sequence makes the oldest held stream win a refilled
  budget; the timer is a `sleep_until` branch gated by `next_wake`. No lost-wakeup path was found.
  A removal can leave one early wake, which simply recomputes the minimum.
- **Budget accounting:** conflation does not consume the shared budget; a denied frame is held and
  retried at `window_start + 1 s` and is never silently dropped.
  `terminal_budget_flushes_pending_streams_without_starvation` covers two streams sharing a
  one-frame window.
- **Fast vs terminal:** `latest_value` remains `bookTicker`/partial depth, conflation remains
  terminal-only, and the fast tests still receive every update.
- **Snapshot boundary:** the receiver is registered before the state lock, inputs are cloned under
  the lock, and encoding runs after it.
  `concurrent_subscribes_keep_the_depth_boundary_during_feed_updates` checks eight subscribers
  against a moving delta stream.
- **Locking:** standard-library mutexes protect only short map/vector operations; the per-key
  newest-bar lock and the retention cache lock are held across one SQL query; the handler gate and
  query gate are acquired in one direction only, and no code waits for the handler gate while
  holding a query slot.
- **SQL/input safety:** symbol/table identifiers and range values use the existing validated paths;
  the catalog adds no request-controlled SQL.
- **Zero-copy:** raw frames are `ByteString` over the shared `Bytes`; combined frames still allocate
  the one contiguous envelope a WebSocket text frame requires, but no longer pay a second write
  copy.

## Verification

- `cargo test` in `market_data_system`: 104 lib, 33 history and 33 WebSocket tests; all test
  binaries pass.
- `cargo clippy --all-targets -- -D warnings` and `cargo fmt --all -- --check`: pass.
- `ws_fanout --clients 16 --updates 400 --rate 2000` terminal/default: 48 frames delivered, 0
  errors, 0 EOFs, 0 closes; the final-value flush did not block.

No blocking findings remain for #19.
