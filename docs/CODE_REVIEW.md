# Open Code Review — whole codebase (outstanding findings)

> **Status (2026-12-16): historical review record, condensed with open-item tracking.**
> Original reviews were performed 2026-11-25 (delegation/OCR v1.14.3; range root
> `41da9624…` → `HEAD`) and a targeted 2026-11-25 performance/security pass, with a 2026-12-04 #19
> addendum. Findings fixed in the intervening batches were removed from the active reports; the
> remaining security/lab findings are tracked as P0/P1 gates and hardening in [`TODO.md`](../TODO.md)
> (`#1a/#1c/#1d/#1e`, `#7b/#7c`, `#29`, `#61a`, `#38`, etc.). This condensed file preserves the
> remaining findings, accepted trade-offs and the verification history; full original text is in
> git history (`git log -- docs/CODE_REVIEW.md`).

## Coverage (original whole-codebase review)

| Metric | Value |
|---|---:|
| Reviewable files | 205 |
| Reviewed | 191 |
| Skipped (reason) | 14 (generated Archify/static HTML, LICENSE/dockerignore, vendor assets) |
| Original findings | 43 |
| Outstanding then | 2 |

All reviewed paths were additions in the initial range; skipped files were generated artifacts
(Archify HTML, `k8s_control_plane/static/index.html`, LICENSE/dockerignores) or vendored/static
assets (`web/app.css`, TradingView lightweight-charts v5.3.0 Apache-2.0 with notices,
the removed `order_system/web/app.css`). Spot-checks ruled out suspected issues: backup uninstall patch indices,
fuzz snapshot version, symbol validators, duplicate-name inserts, console event wiring, terminal
leverage handling, TDengine HA `TAOS_FQDN`, market-data driver flags, replay response text,
`check-30m-rollup.py` Decimal comparison, orbstack dual-fsync check, `RaftThread` startup channel,
event long-poll wakeups, WAL recovery framing, gRPC stream/snapshot lifecycle, and the
`order_system` depth finding (visible tranche is `Order.volume`, reserve is `hidden_volume`, depth
sums `Order.volume`).

## Part I — remaining whole-codebase findings

| Path | Issue | Category | Current status (2026-12-16) |
|---|---|---|---|
| `k8s_control_plane/deploy/prometheus/grafana.yaml` | Hard-coded `admin`/`admin` credentials on Ingress-exposed Grafana without TLS/auth (Prometheus lifecycle endpoint was removed in the fix pass) | security | **Open** — Secret-backed credentials/gateway auth/TLS needed; maps to TODO `#1d` (and lab observability hardening) |
| `k8s_control_plane/deploy/tdengine-ingress.yaml` | Plaintext REST with default `root:taosdata` and no NetworkPolicy (lab-only by documentation; production overlay must not reuse it) | security | **Open** — Secret-backed TDengine credentials/TLS and NetworkPolicy/default-deny; maps to `#1d`/`#7b` |

## Part II — performance and security review (remaining findings as of 2026-12-16)

Original dates/method: 2026-11-25 targeted manifest/source audit on top of Part I; dependency check
`npm audit --package-lock-only --omit=dev` in `trading_terminal` = 0 vulnerabilities; `cargo audit`
was unavailable then (later `#7a` added lockfile audits/SBOM). Summary originally: performance 10
findings → 3 outstanding; security 23 → 19 outstanding. Fixed items were removed from the report;
the status below reflects later hardening (#14a/#14b/#14c, #7a, managers/Pod Security, etc.) and
remaining TODO gates.

### Remaining performance findings (low, accepted)

- `market_data_system/src/session.rs` combined-mode framing allocates one contiguous envelope per
  subscriber (`wrap`, required for WebSocket text framing; former extra `to_vec`/`String` copy in
  writer gone, frames written as `ByteString` over shared `Bytes`). Existing `ws_fanout` numbers
  make the remaining envelope an optimization, not a blocker.
- `k8s_control_plane/src/api.rs` `store.snapshot()` clones catalog per request and `render_*`
  rebuilds full manifest lists for detail views; fine at current scale, not O(1) in CR count.
- `market_data_system/src/feed.rs` `bar_quote.retain` scans accumulator per fill batch; bounded to
  two windows per interval, minor.

**Checked and sound (performance):** WAL batching/no-fsync production profile, snapshot encode
outside state lock, inline `SmallVec` apply buffers, bounded event window/market-data queues, bar
history 1,000 entries, terminal trades 60, depth capped 200 levels, TDengine batched writes/time-
bounded selects/`CAST(... AS VARCHAR)` reads, `/klines` limit cap 1,000, bounded WS queues/slow-
consumer close, and `ws_fanout`/`read_e2e`/`apply_path` baselines in `PERFORMANCE.md`. No benchmark
was run as part of that review pass; numbers quoted are from existing docs.

### Remaining security findings

**Critical as shipped — known P1/P0 gap (S1): unauthenticated manager API.** At review time no
auth/authz/CSRF/rate-limit on manager routes (`create_shard`, `upgrade_shard`,
`create_order_system`, `create_market_data_service`, `upsert_bundle`); plaintext manager host with
ServiceAccount able to write CRs/delete PVCs. Later hardening added per-request nonce CSP, strict
cross-origin mutation guard (`Origin` vs `Host`/`Sec-Fetch-Site`), `X-Request-ID` propagation/audit
`requestId`, image digest/precondition validation and Pod Security for the manager Deployment, but
**manager/console OIDC+RBAC+TLS and authenticated actor attribution remain open** (`#61a`, `#1a`).
Fix: OIDC/mTLS + authorization and CSRF tokens, image allow-list/signature enforcement, per-action
approval for destructive operations, narrower ServiceAccount.

**High**

- **S2 engine console actions unauthenticated/re-exported publicly** — actions require `X-Console-Action`
  and an Origin match only if `Origin` is present, and manager proxy allow-lists action paths. Later
  cross-origin guard/CSP help browser abuse but not curl; **still open** under `#1a/#61a` (auth for
  console actions, remove action proxy from public host, verify nonce/token rather than header
  presence). Purge capped at snapshot index, so not direct log loss.
- **S3 Raft/admin endpoints have no auth** — `/init`, `/add-learner`, `/change-membership` accept
  arbitrary addresses from any admitted pod; gRPC has no TLS/interceptor. Internal-by-design;
  snapshot-staging concurrency cap fixed. **Open** under `#1a` internal identity/TLS and `#40a`
  ledger service auth; engine order writes can be disabled with `MATCHENGINE_HTTP_WRITES=0`/
  `spec.httpWrites: false`, but admin RPCs remain network-trust based.
- **S4 TDengine default `root`/`taosdata` over plaintext HTTP** — `MarketDataHistory` had no
  Secret-backed credentials/TLS; lab REST Ingress publishes default creds and production overlay
  reused renderer. **Still open** under `#1d` credentials/TLS and `#7b`/`#29` lab ingress hardening
  (see MDS audit MDS-I21).
- **S5 unauthenticated order entry and symbol configuration** — `/api/v1/orders`, cancel/amend and
  `/symbol` rely on `X-Demo-Action` + optional Origin; caller-supplied `user_id`; production overlay
  uses same renderer and terminal proxies same-origin. **Still open** (`#1a/#1b/#61a`; user auth
  postponed with user management); spot ledger enforcement bounds financial impact but not identity
  spoofing/ConfigureSymbol before lock.

**Medium**

| # | Issue | Status / fix |
|---|---|---|
| S7 | Lab Grafana default admin credentials on unauthenticated plaintext Ingress (Prometheus lifecycle flag removed) | **Open** — Secret/auth/TLS or exclude from production overlay (`#1d`/lab hardening) |
| S9 | Supply-chain pinning (Actions tags, mutable base images, `permissions`) | **Fixed** 2026-12-13 `#7a` — SHA pins, manifest-digest base images, `check-pins.py`, RustSec `cargo audit`, SPDX SBOM workflow |
| S10 | Namespace Pod Security/default-deny (only `match-control` had labels; no default-deny/TDengine policy; Loki hostPath) | **Partially fixed** — manager Pod Security and rendered per-shard policies exist; namespace default-deny/TDengine policy remains `#7b/#7c` |
| S12 | WebSocket amplification (one client can consume global receiver budget; per-IP quotas/lower terminal stream cap missing) | **Partially fixed** — 16,384-receiver budget, per-connection/process byte budgets, connection limits and slow-consumer `1013` landed (#18b/#19); per-IP quotas/Origin-Host boundary remain MDS-I09 / `#1c` |
| S13 | Unauthenticated read surfaces (`/api/v1/{audit,catalog,backup-status,images}` and manifests) | **Open** with S1/`#61a` auth layer; manager GUI CSP/security headers and request IDs added (#14a/#14b) |
| S14 | History DSN credentials in CRD (`MarketDataHistory.url` plain string can embed user:password in etcd/backups) | **Open** — Secret-backed DSN (`#1d`) |
| S15 | Overbroad RBAC (`bridge` ClusterRole, `match-backup` cluster-wide pod create) | **Open** — namespace-scoped Roles/restricted pod creation (`#7c`) |

**Low (status)**

- CSRF guards were presence checks, not tokens: manager browser mutations now enforce same-origin
  (`Origin` vs `Host`/`Sec-Fetch-Site`) and nonce CSP; true authenticated tokens/nonce values remain
  with `#1a/#61a`.
- `client_order_id` dedupe fixed 262,144 map: still a bounded map; ledger pinning/lookup/quarantine
  mitigates stuck intents (see ledger docs); engine eviction risk remains an accepted design limit.
- Internal error strings on 500: manager/API error envelopes now carry `requestId` (#14a); some
  internal engine error text remains; correlation IDs are preferred.
- `match_engine/docker/linux.Dockerfile` runs root and installs iptables (lab partition tool only):
  **Open** — keep out of production images (`#29`).
- ingress-nginx ClusterRole can read Secrets cluster-wide: **Open** — standard controller RBAC, no
  TLS secrets today; `#29`.
- `/events` long-poll had no admission gate: **Fixed** — `--max-inflight-event-waits` admission and
  `test_events` admission test landed (#14c), `/events/admission` counters exposed.
- Manager GUI lacked CSP/security headers: **Fixed** (#14b/#14a) — nonce CSP/security headers,
  request IDs, Origin/Host/Sec-Fetch-Site checks; HTML escaping was already consistent.

**Checked and sound (security, retained):** TDengine SQL values/identifiers validated and typed;
backup paths reject traversal and HMAC-SHA256 drill signatures require minimum key length; archive/
replay paths validate symbol charset; console proxy allow-lists paths/rejects dot segments; body
caps (engine 1 MiB, BFF 1 MiB, axum 2 MiB + explicit proxy cap), `client_order_id`/read-key
validation, event page/batch caps, write admission, gRPC 64 MiB/snapshot 256 MiB with CRC+postcard
and four-stream staging cap, WS stream/connection caps; engine/market-data/order/manager/operator
images run non-root with dropped caps/read-only root/seccomp; no privileged/hostNetwork/
cluster-admin in `deploy/`; production images digest-pinned; secrets/generated patches gitignored/
examples placeholders; React/static consoles escape/CSP and no CORS; `npm audit` clean (Rust
advisory scan added later via #7a). The Part I/II fixes were verified with all crate tests, Clippy/
fmt, terminal build and Kustomize build.

## Part III — Review of the #19 WebSocket/history read-path change (2026-12-04)

**Scope:** the then-uncommitted #19 change in `market_data_system` (`session.rs`,
`history/catalog.rs`, `history/query.rs`, `server.rs`, tests/docs). Method: full diff read; async/
locking/timer/budget/error-path/SQL-semantics review; `cargo test` (103 lib + 32 history + 30
WebSocket at the time), Clippy/fmt, 16-client/400-update `ws_fanout` terminal smoke and an
independent second pass. **Verdict:** no blocking findings remained for #19; two important
regressions and low defects found during review were fixed; six low trade-offs accepted and
documented, then a follow-up (#19a) closed R6/R7/R8/R10 and added timing coverage.

**Fixed during review:** R1 pipelined `/klines`/`/bars` could exceed query admission bound (added
second query-slots semaphore and wrapped every read probe); R2 default-range `last_ts` served from
500 ms cache (now fresh query-gated point lookup; cache only for source selection); R3 explicit-range
requests probed/discarded global rollup source (skip); R4 empty newest-bar results used positive 500
ms TTL (empty 50 ms, hits 500 ms).

**Accepted/follow-up trade-offs:**

- R5 verified `KEEP` cached 60 s: operator KEEP changes can classify a range against the old
  boundary for up to 60 s; accepted because KEEP is a migration setting (still accepted; alternative
  is retention query per request).
- R6 cold-cache retention not single-flight → **closed #19a**: `HistoryCatalog::retention` holds its
  cache mutex across a cold probe and re-checks; concurrent readers share one query/slot; errors not
  cached; 10 s timeout bounds probe.
- R7 pipelined joins wait for all siblings → **closed #19a**: `/klines` page + previous-close use
  `tokio::try_join!`, early failure drops other future and returns `503` immediately; log names probe.
- R8 held latest values outside queue-byte counters → **closed #19a**: `PendingValue` reserves bytes
  when held, release/replace/transfer on emit/removal/drop correctly; one exception when value held
  at byte ceiling (final-value correctness wins; shared payload unaccounted).
- R9 `terminal_conflated`/`terminal_throttled` mean deferred, not dropped → **accepted** to avoid a
  metrics break; docs/README state deferrals and held value always delivered.
- R10 held frame could race `UNSUBSCRIBE` ack / full command queue could leave subscription alive →
  **closed #19a**: `ForwardCommand::Remove` carries one-shot ack, forwarder drops receiver/held value
  before replying; removal retries bounded async send; session close releases on expiry. A frame
  already accepted by outbound queue before removal can still arrive after ack (normal in-flight).

**Checked and sound (retained):** pending latest-value state (one slot/subscription, earliest
deadline, monotonic sequence ordering, sleep_until gated by next_wake, no lost wakeup); budget
accounting (conflation doesn't consume shared budget; denied frame held/retried at
`window_start + 1 s`, never silently dropped; two streams sharing one-frame window covered); fast
vs terminal semantics (latest-value conflates terminal only; fast gets every update); snapshot
boundary (receiver registered before state lock, inputs cloned under lock, encode after; eight
subscribers vs moving delta covered); locking (std mutexes short map/vector ops; per-key newest-bar/
retention locks across one SQL query; handler/query gates acquired one direction; no wait on handler
gate holding query slot); SQL/input safety; zero-copy raw frames as `ByteString` over shared
`Bytes`, combined envelope still allocates one contiguous WebSocket text frame but no second write
copy.

**Test/verification history:** catalog split into deterministic `with_ttl` hit test and integration
coalescing/retention test; default-range freshness regression; #19a unsubscribe-with-pending and
superseded-held reservation tests; conflation test sends both updates before reading; cold
retention single-flight concurrency test. Final verification then: `cargo test` (104 lib + 33
history + 33 WebSocket), Clippy/fmt pass, `ws_fanout --clients 16 --updates 400 --rate 2000`
terminal/default delivered 48 frames/0 errors/closes with no blocked final-value flush. No blocking
findings remain for #19; later market-data audit/checkout issues are tracked separately (see
`MARKET_DATA_SYSTEM_AUDIT_2026-11-30.md`, `TODO.md`).
