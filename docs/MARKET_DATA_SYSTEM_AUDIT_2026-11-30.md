# Market-data system audit — 2026-11-30

> **Status (2026-12-16): archived point-in-time audit, condensed with current dispositions.**
> The audit was performed 2026-11-30 on `market_data_system/` and its rendered deployment path in
> `k8s_control_plane/`; it changed no production source. The original report had 4 blocking, 37
> important and 7 suggestion-level findings; subsequent remediation is recorded in §2 and TODO
> History. This condensed file retains the verdict, verification evidence, each finding's
> disposition and the still-open residuals (which are tracked in `TODO.md`; see §4). The full
> original finding descriptions/evidence line numbers are in git history
> (`git log -- docs/MARKET_DATA_SYSTEM_AUDIT_2026-11-30.md`).

**Scope:** WebSocket/API abuse, async correctness, ingestion recovery, TDengine history, leases,
REST tail, deployment controls, tests and observability. The pre-existing
`market_data_system/benches/ws_fanout.rs` change was untouched by the audit; neither the fan-out
benchmark nor the soak/stress workload was run by the audit. The separate
[`MARKET_DATA_FANOUT_STRESS_2026-11-30.md`](./MARKET_DATA_FANOUT_STRESS_2026-11-30.md) report was
read as corroborating context only.

**Original verdict:** request changes before production-ready. Current state: all blockers and the
substantive correctness/security findings were remediated in 2026-12-01–12-09 passes with normal CI
coverage and live OrbStack validation (§3), except the open residuals in §4. Active TODO gates
(`#1c/#1d/#31/#18c/#15/#10/#17`, etc.) track the remaining production hardening; this document is
no longer an active work queue.

Severity meanings from the audit: **blocking** = can corrupt served/durable data or gives a remote
client a direct availability attack; **important** = material production risk under a credible
failure/deployment/abuse scenario (fix or accept with owner/test); **suggestion** = hardening/
operability/contract improvement. "Confirmed defect" = path demonstrable from code/runtime probe;
"risk" = failure mode exposed but impact depends on load/config/upstream; "unknown" = not validated.

## 1. Verification performed (at audit time)

| Check | Result |
|---|---|
| `cargo test --manifest-path market_data_system/Cargo.toml --lib --tests` | Passed 36 lib + 3 binary + 1 archive + 13 WebSocket tests; TDengine integration reported ok but silently skipped (`TDENGINE_URL` unset) |
| `cargo test --manifest-path market_data_system/Cargo.toml --features aeron,aeron-precompiled --test aeron` | Passed 2 Aeron IPC/snapshot-request tests |
| `cargo check`/`cargo clippy --all-targets -- -D warnings`/`cargo fmt --all -- --check` | Passed (benches excluded because another agent owned `ws_fanout.rs`) |
| Runtime probe `/klines?interval=0ms&startTime=1` | Reproduced divide-by-zero panic/empty reply (blocker B01) |
| Runtime probe mock TDengine `bar_state` ISO timestamps | Confirmed timestamp decode as zero/header drift (I01/I02) |
| `cargo audit` | Unavailable; no dependency-advisory conclusion claimed |
| Separate stress report | 2,048 one-stream loopback clients completed with reduced limits; did not invalidate byte/amplification risks |
| `git diff --stat -- market_data_system ':!market_data_system/benches/ws_fanout.rs'` | No source diff from the audit |

The then-existing suite had useful functional coverage but did not exercise security limits,
reconnect loss, late-data corruption, failed-write checkpointing or deployment-policy compatibility;
those tests were added with the remediations.

## 2. Remediation history and finding dispositions

**Remediation timeline (condensed):** commit `eedf9e1` fixed all four blockers plus MDS-I18 and
MDS-SQL05. The 2026-12-01 working tree fixed MDS-I01/I02/SQL03/SQL08/SQL09, then batches closed
MDS-I06/I07/I08/I19/SQL04, the B03/B04 follow-ups (gaps/finality/timestamp/allocator/spool),
MDS-I05/I04/SQL01/S06, MDS-I17/I24 and the critical-task part of S05, MDS-I10/I11/I14/I15 and
bounds for I03/I12/I26, MDS-I20/I22/SQL02/SQL07/SQL10/SQL11 plus configurable I23 fallback, and
MDS-I13/I16 on 2026-12-03 (#19, including final-value flush, snapshot encoding outside lock,
zero-copy raw writes and `/klines` catalog caching); #19a closed the low residuals. The 2026-12-09
#18b work recorded aggregate/byte budgets and tiers; the 2026-12-15 #2 acceptance pass closed the
remaining `410`/pre-listing, duplicate-timestamp/audit-allocator, `REPLICA 3`/`VGROUPS 3` and
non-UTC `INTERVAL(24h)` live checks. Later code also compacts `bar_state` to one current row per
symbol (`prune_state_keep_latest`) and exposes configurable TDengine query timeout/breaker.

| ID | Disposition (2026-12-16) | Notes / tracking |
|---|---|---|
| MDS-B01 | **Fixed** `eedf9e1` | Reject zero/unsupported intervals before arithmetic/store; regression tests |
| MDS-B02 | **Fixed** `eedf9e1` | Typed source-loss/reconnect/decode signals, stale-depth gating, coalesced snapshot requests, generation gating |
| MDS-B03 | **Fixed** `eedf9e1` | Late windows re-derived from exact retained fills; substituted/missing inputs blocked/revised with audit |
| MDS-B04 | **Fixed** `eedf9e1` | Per-interval durable cursors after successful upserts; lag/finality/reconcile/startup; bounded 1 Gi writer spool PVC; live TDengine validated |
| MDS-I01 | **Fixed** 2026-12-01 | Strict TIMESTAMP decoder for bar/state/gap rows; strict boolean; tests |
| MDS-I02 | **Fixed** 2026-12-01 | Event-time watermark sealing/finality, no wall clock/heartbeat finality |
| MDS-I03 | **Fixed** 2026-12-01 | `/bars` range clamp, overlap-bounded gap SQL, 32 MiB response cap, query admission/timeout/breaker, chunked flush; timeout/breaker configurable |
| MDS-I04 | **Fixed** 2026-12-01 | `k.seq`/`k.rev` live/replayed; monotonic persisted repair floor; `410`/`X-Bar-Oldest-Seq`; tests |
| MDS-I05 | **Fixed** 2026-12-01 | Trade-log adjacency no longer creates gaps; typed loss ranges; exact sealed-window close; interval-scoped gaps; `/bars` 409 + `/klines` header; archive/reconciler is separate TODO `#17` |
| MDS-I06 | **Fixed** 2026-12-01 | `bar_state.fence` monotonic pre/post check, stale writer clears pending/holds finality, one-replica `Recreate`/HPA max 1; live split-brain drill remains TODO caveat |
| MDS-I07 | **Fixed** 2026-12-01 | Explicit `BackfillOutcome` complete/resume cursor; Binance page semantics; per `(symbol, interval)` cursors |
| MDS-I08 | **Fixed** 2026-12-01 | Per-symbol live/REST merge lock around read→upsert→close; failed-close retry |
| MDS-I09 | **OPEN** | No Origin/Host allowlist or per-IP quota in service; rendered Ingress is catch-all. Tracked with security hardening TODO `#1a/#1c` (see §4) |
| MDS-I10 | **Fixed** 2026-12-01 | Atomic connection admission permit + rejected counter |
| MDS-I11 | **Fixed** 2026-12-01 | Write deadlines/close `1013` on queue overflow/backpressure handling |
| MDS-I12 | **Fixed** bounds | One multiplexed forwarder/connection, global receiver/subscription budget (16,384) + per-connection limits; 4,096×1,024 rejected by design; tiers recorded #18b |
| MDS-I13 | **Fixed** 2026-12-03 #19 | Final-value delayed flush, held-value reservation, earliest-deadline ordering; metrics mean deferrals |
| MDS-I14 | **Fixed** 2026-12-01 | All inbound frames rate-limited, Ping→Pong, write timeout, control errors |
| MDS-I15 | **Fixed** 2026-12-01 | Bounded/debounced NATS snapshot-request queue |
| MDS-I16 | **Fixed** 2026-12-03 #19 | Shared `Bytes`/zero-copy writes, snapshot encode outside shared lock |
| MDS-I17 | **Fixed** 2026-12-01 | Feed identity/stream/body validation; quarantine on mismatch |
| MDS-I18 | **Fixed** `eedf9e1` | Malformed frames/typed loss signal; no silent drop |
| MDS-I19 | **Fixed** 2026-12-01 | Streaming spool replay, torn-tail repair, bounded 1 Gi PVC; live validated |
| MDS-I20 | **Fixed** 2026-12-01 | `auto_create=false` read-only `verify_schema`, no DDL/DML |
| MDS-I21 | **OPEN** | CRD/renderer still cannot supply Secret-backed TDengine credentials/TLS; HA manifest docs reference nonexistent field. TODO `#1d` |
| MDS-I22 | **Fixed** 2026-12-01 | History pods carry `matching.io/role: market-data`; egress admits lab and HA TDengine selectors |
| MDS-I23 | **Partially fixed** | Production renderer accepts configurable API CIDR/ports; production CRs must set them; lab fallback remains. Keep policy in production overlays/TODO `#7b` |
| MDS-I24 | **Fixed** 2026-12-01 | Critical feed/history/HTTP task drop guards → `/health` 503 + exit for restart; discovery-controlled stop drains without failure |
| MDS-I25 | **OPEN** | NATS production auth/mTLS credentials not exposed; URLs can be logged/rendered verbatim. TODO `#1d` (NATS/TLS) / `#18c` |
| MDS-I26 | **Fixed for bounded bytes** | Per-connection/process byte budgets (`--max-queue-bytes` 1 MiB, `--max-total-queue-bytes` 256 MiB), 16,384 receiver budget, documented 4,096×4 / 16×1,024 tiers (#18b); full global admission/memory curve remains optional profiling |
| MDS-I27 | **Partially addressed** | Security/failure/saturation tests added with remediations and #18b/#19a; remaining observability panels/alerts tracked TODO `#15/#62g`, real transport load `#18c` |
| MDS-S01 | **OPEN** | REST/TDengine reqwest clients still follow redirects / accept operator URLs; disable or revalidate redirects and require HTTPS outside lab. Tracked in TODO `#1c` URL/redirect policy |
| MDS-S02 | **Fixed** 2026-12-13 #7a | Pinned Actions/base image digests, `check-pins.py`, RustSec `cargo audit`, SPDX SBOM workflow |
| MDS-S03 | **OPEN** | Archive/JSONL durability/object-or-PVC retention/checksums/rotation; TODO `#31` |
| MDS-S04 | **OPEN** | Public trade-ID saturation/collision bounds; TODO `#31` |
| MDS-S05 | **Partial** | Critical feed/history/HTTP task guards + discovery per-symbol drain implemented; detached JSONL/channel source task join remains a residual (see §4) |
| MDS-S06 | **Fixed** 2026-12-01 | `/bars` window alignment/inclusive open end/source selection/default sealed window; `/klines` ETag/`X-Bar-Next`; tests |
| MDS-SQL01 | **Fixed** 2026-12-01 | Rollups no longer aggregate log/ordinal independently; coherent trade-id pairs |
| MDS-SQL02 | **Fixed** 2026-12-01 | Renderer requests/verifies HA replica/vgroups policy; production profile |
| MDS-SQL03 | **Fixed** 2026-12-01 | Range-aware 5m→1m source selection; errors fail closed/503 instead of fallback |
| MDS-SQL04 | **Fixed** 2026-12-01 | Strictly increasing monotonic audit timestamps; shared merge lock; live concurrent test remains an acceptance item |
| MDS-SQL05 | **Fixed** `eedf9e1` | Non-2xx or missing `code` responses rejected; cannot advance durable frontier |
| MDS-SQL06 | **Fixed after audit** | `bar_state` only writes on change and compacts to one current row per symbol; earlier append-only growth resolved |
| MDS-SQL07 | **Fixed** 2026-12-01 | UTC `INTERVAL(24h)`/`INTERVAL(72h)` day rollups; non-UTC server acceptance (#2) |
| MDS-SQL08 | **Fixed** 2026-12-01 | Retention/first_ts classification → `410` expired/pre-listing; live #2 acceptance |
| MDS-SQL09 | **Fixed** 2026-12-01 | Pre-write DECIMAL range guard; exact decimal tests |
| MDS-SQL10 | **Fixed for active writer** | Open gap notices refreshed within KEEP; stopped writer longer than KEEP can still lose notices (documented residual; independent-retention audit is the full fix, not currently scheduled) |
| MDS-SQL11 | **Fixed** 2026-12-01 | Database identifier validation matches TDengine rules |

## 3. Live validation and audit evidence (history)

- **2026-12-01, TDengine 3.3.6.13, `matchengine-marketdata:history-arm64-v17`/v18:** deployed to
  OrbStack `match-eu-1`, five services (four writers, one read-only global). Verified event-time
  sealing (`sealed_through = event_watermark - 1500 ms`, finality flips on durable gaps/lag), exact
  `/klines`/`/bars` 18-decimal values with revision/seq headers, a writer with 104k legacy durable
  gaps staying non-final/read-only agreeing, `bar_state.fence` migration and stale-writer rejection,
  fence-99 manual row causing writer to halt/rebuild on restart, 1 Gi RWO spool PVC bound on
  one-replica `Recreate`/HPA-max-1 writer, a post-fill pod deletion replaying the spooled trade,
  and TDengine pod deletion/recovery returning `503` then serving stored bars. Fixed deployment-only
  defects: backtick-quoting reserved `keep` column and reconciling `bar_state.first_ts` with the
  earliest stored 1s row. Earlier #16 schema/query check upgraded a legacy `bar_gaps` stable in
  place (`ALTER STABLE ... ADD COLUMN i/reason/detail`) and verified interval-scoped gaps/values.
- **2026-12-15 #2 acceptance:** closed `410`/pre-listing after short `KEEP` (30 days; TDengine
  `KEEP >= 3*DURATION`, one-day database creation), duplicate-timestamp replacement vs monotonic
  audit allocator, `REPLICA 3`/`VGROUPS 3` on three dnodes plus a three-mnode K8s HA profile, and
  UTC `INTERVAL(24h)` on a non-UTC server. Multi-tier `KEEP` remains rejected by design.
- **Still unverified/evidence-only:** a true concurrent two-writer split-brain drill with the
  one-replica gate (TODO caveat, History writer rollout); concurrent live gap/revision writes on
  real TDengine; archive importer/reconciler/restore idempotency (P2 TODO `#17`); HA manifest IPv4
  bridge/adapter reachability; and production multi-host NATS/Aeron/TLS (TODO `#10/#18c/#1d`).

## 4. Remaining open findings / residuals (cross-checked 2026-12-16)

These are the only items from this audit not closed by code/tests/live checks; they are preserved in
`TODO.md` (existing gates/caveats; no new issue numbering):

1. **MDS-I09 — service-boundary hardening:** add Origin/Host allowlist or mandatory authenticated
   proxy mode, per-IP/connection/control quotas and a route allowlist for `/metrics`/`/info`/
   `/klines`/`/bars` vs public WS; avoid a catch-all Ingress. Maps to security gates `#1a/#1c`.
2. **MDS-I21 — TDengine credentials/TLS:** wire Secret-backed user/password and verified TLS
   through `MarketDataHistory`/renderer and the HA manifest; no literal/default credentials in
   production manifests. Maps to `#1d` (and `#7b` policy work).
3. **MDS-I25 — NATS auth/mTLS:** expose credentials/NKey/mTLS for Profile N deployments and stop
   logging/rendering secrets verbatim. Maps to `#1d` (and `#18c` load evidence).
4. **MDS-S01 — outbound URL hardening:** disable or revalidate redirects on REST-tail/TDengine HTTP
   clients and require HTTPS outside explicit lab mode. Maps to `#1c` (redirect/URL policy).
5. **MDS-S03/MDS-S04 — archive durability and trade-id bounds:** object/PVC retention/checksums,
   replay through assembler, archive fsync/rotation semantics and collision-free public trade IDs.
   Tracked as `#31`.
6. **MDS-S05 residual — detached source-task lifetime:** critical feed/history/HTTP tasks and
   discovery-controlled per-symbol stops are supervised; the small JSONL/channel source task in
   `source.rs` is still detached rather than joined into the task-health watchdog. Low-risk residual.
7. **Evidence residuals (not code defects):** live two-writer split-brain/spool eviction drill
   (TODO History writer caveat), concurrent live gap/revision writes on TDengine, archive
   importer/reconciler (`#17`), and multi-host transport/TLS/HA acceptance (`#10/#18c/#1d`).
   `MDS-I23` production CRs must set API CIDR/ports explicitly; `MDS-SQL10` gap notices can expire
   if a writer is stopped longer than `KEEP` without an independent audit store.

## 5. What was already sound / explicit unknowns

**Already correct at audit time:** protocol parsing bounds/whitelists; WebSocket handshake/64 KiB
default frame limits; bounded queues/broadcast/snapshot attach ordering; non-root/dropped caps/read-
only root/seccomp/no service-account token except Lease writers; strict identifier/escape rules and
exact DECIMAL canonical text/VARCHAR reads without floats; blocking I/O isolation (Aeron handles/
spool fsync on blocking threads; async file I/O for JSONL/archive); safe test-page DOM/CSP; useful
functional coverage (snapshots, multi-symbol, fast/terminal separation, exact streams, replay,
Aeron round-trips) and locked CI/clippy jobs.

**Explicit unknowns/limits of the original audit:** no thousands-of-connections stress run (the
separate report measured 2,048 one-stream loopback clients, not the configured 4,096/1,024 aggregate);
no live TDengine was available to the audit itself (gated test skipped; later live #2/#16 passes
covered it); multi-host Aeron/NATS failover, private-CA TLS, gateway Origin/auth/rate-limit behavior
and production CNI DNAT were unavailable; `cargo audit` was unavailable to the auditor (later #7a
added workflow scanning); no unsafe code in `market_data_system/src` (native Aeron is FFI surface).

**Related current docs:** [`market_data_system/README.md`](../market_data_system/README.md),
[`HISTORICAL_BARS.md`](./HISTORICAL_BARS.md), [`MARKET_DATA_PLAN.md`](./MARKET_DATA_PLAN.md),
[`MARKET_DATA_WEBSOCKET.md`](./MARKET_DATA_WEBSOCKET.md),
[`AERON_SOLUTION.md`](./AERON_SOLUTION.md), [`AERON_K8S_MESSAGE_BUS.md`](./AERON_K8S_MESSAGE_BUS.md),
[`PERFORMANCE.md`](./PERFORMANCE.md), `TODO.md` (`#1c/#1d/#31/#18c/#17/#15/#10`).
