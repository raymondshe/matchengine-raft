# TODO

Last reviewed: 2026-12-17. Working roadmap only; completed detail lives in
[`docs/HISTORY.md`](./docs/HISTORY.md) and git history (`git log -- TODO.md`; check out an earlier
`TODO.md` for the full record). Measurements remain in
[`docs/PERFORMANCE.md`](./docs/PERFORMANCE.md). See `AGENTS.md` for commands and the current branch
state. References below to **History** point to [`docs/HISTORY.md`](./docs/HISTORY.md).

## Current baseline

The engine runs OpenRaft 0.10.2 with a segmented WAL, snapshot v11 and wire v7, exact 18-scale
`Fixed` values, the v11 order-type set with STP and asset-aware fees, a replicated event log,
local-lease reads, bounded admission and Aeron/NATS market-data egress. One process or cluster
trades one symbol; multi-symbol isolation is deployment-level.

The spot ledger, perp ledger and options ledger are separate OpenRaft services:
`ledger/` (wire 6, snapshot 7), `perp_ledger/` (wire 8, snapshot 8) and `options_ledger/`
(own wire/snapshot release train). The spot and perp ledgers implement order intents, replicated
outbox leases, ordered engine-event application, settlement and the spot escrow bridge.
Perpetual V1 is landed (isolated-margin positions, mark/funding, liquidation/ADL/backstop,
conditionals/routing, workers and the BFF/terminal surface). Options V1 is complete: the options
ledger, dynamic market-data discovery, off-ledger pricer/risk service, BFF/Binance-compatible
REST surface, expiry/risk workers, control plane, supervisor family shard, worker supervisors and
the chain-first terminal are live; implementation slices #47–#56, #57a–#57g and #58 are complete.
The #53 `LiveContract` read model (#53a–#53d/#53f) is landed; only the optional direct-etcd #53e
remains deferred. The #57 1M-position/snapshot acceptance rerun is the remaining options evidence.

The Kubernetes control plane (`k8s_control_plane/`) manages the `matching.io/v1` CRDs through the
API server with a Lease-elected operator, one-pod-at-a-time rolls, release/capacity gates,
scheduled signed backups and a manager GUI/API. The quickstart lab (`match-quickstart`) runs the
146-contract options chain across four expiries plus spot/perp/options ledgers, the shared order
BFF, market-data service and terminal. The React terminal (`trading_terminal/`) is the shared
chain-first spot/perp/options desk; the live-terminal reviews from 2026-12-17 are triaged into
#64a–#64o below.

**Working order (2026-12-17, post #63 and live-terminal triage #64).** Close the lab-ranked P0
live-terminal blockers (#64a order-state freshness/cache coherence and #64b options pending/HALTED
lifecycle gating), then the security/rollout/feed gates (#20a, #7b–#7c, #13a), the PostgreSQL
projection (#38a–#38e), ledger service auth (#40a/#40c/#39c), the #57 1M-position acceptance
rerun, the remaining P2 product/evidence queue (#33, #41c, #15, #17, #24–#26, #31, #13b, #18c,
#46a, #64g–#64l), and the P3 polish/enhancement items. Keep the P0 internal-security gates and
blocked/multi-host evidence (#1a/#1c/#1d/#1e, #9/#10) in the production-gate track and postponed
user-auth items out of the queue.

The ledger scale implementation (#43c/#43e) and direct-etcd billboard service (#53e) are deferred.
User-management and user-facing authentication work (#1b, #37g, #40b, #18d) is postponed until an
identity service exists. Parent IDs stay stable (`#1`, `#45`, ...); pieces are `#<parent><letter>`,
and a parent closes when every piece closes.

Priority key: **P0** = known correctness/security defect, do first once its gate infrastructure
exists; **P1** = production safety, correctness and operability; **P2** = evidence/verification,
scale, observability and important non-blocking work; **P3** = later/optional. Postponed
user-management/auth items use P3 sequencing even when their eventual production severity is
P0/P1. `Rank` is the current working order; `Pri` is production severity. `Lab` says whether the
full item can be reproduced on the single-host OrbStack lab: **yes** = end-to-end, **partial** = a
meaningful subset, **no** = needs a second host, external object storage/CSI or a blocked
benchmark, **n/a** = documentation. Product critical paths are the strategic exception to the
lab-only ranking rule: options is the current top product priority. Within the lab tier:
correctness/data integrity, security, rollout/evidence, performance, then docs/optional. Items
marked **blocked** are production gates: they stay in the queue but do not count as progress in
this lab.

## Postponed: user management and user-facing authentication

**Decision (2026-12-09).** There is no user-management system (registration, login, sessions,
profiles, API keys, KYC) yet, so all user-facing identity and account features are postponed as a
group. They keep their production severity but are **P3 for sequencing** and are not part of the
ranked queue; do not start them piecemeal. The public gateway (#12) is listed here because it is
also deferred, but it is **P2** (P1 when its trigger fires), not P3. Internal service
identity/TLS, secret rotation, namespace RBAC, operator approvals and ledger service auth are not
user-management features and stay in the security queue. Ledger accounts keyed by a numeric user
id do not require registration, login or sessions; user-ID-keyed partitioning (#43e) has its own
deferred implementation note below.

| Piece | Scope | Status | Revisit condition |
|---|---|---|---|
| #1b | Per-route permissions, session-bound `user_id`, test/live isolation | postponed | User/session service exists |
| #37g | Signed exchange API (`X-MBX-APIKEY`, HMAC, `recvWindow`, per-key permissions) | postponed | API-key issuance and quota policy exist |
| #40b | Withdrawal holds, approvals and allowlists | postponed | User balances/withdrawal policy and custody flow exist |
| #18d | Multi-host TLS/auth capacity run | postponed | End-user auth is deployed |
| #12 | Public gateway | deferred (P2) | Secured public edge and a second client exist |
| #46g compliance | KYC/eligibility/compliance residuals | postponed | User identity and jurisdiction policy exist |
| Terminal OAuth star check | Verify a GitHub star instead of the local acknowledgement | postponed | OAuth app, backend session and HTTPS callback exist |

**Revisit trigger:** an identity service (registration, login/session, API keys, withdrawal policy
and audit) is selected and deployed. Re-rank #1b, #37g, #40b and #18d together, and add conformance
tests for session isolation, key permissions, withdrawal idempotency and audit.

## Deferred: ledger scale implementation (#43c/#43e)

**Decision (2026-12-09).** The shared spot/perp scale and storage design is complete in
[`docs/LEDGER_SCALE_DESIGN.md`](./docs/LEDGER_SCALE_DESIGN.md), and the #43d 1M-account
restart/soak is good enough for the current planning horizon. The implementation is deferred to a
later phase; keep the design and sizing in `docs/` as the reference. Do not start the RocksDB
`LedgerStore`, range router or shadow migration ad hoc.

Deferred pieces:

- **#43c (deferred — P3 implementation)** — RocksDB/LSM `LedgerStore` under OpenRaft, snapshot
  checkpoints and crash/replay benchmark.
- **#43e (deferred — P3 implementation)** — product-scoped user-range cells, sequence→cell router,
  cross-cell clearing postings and shadow-cell migration drill.
- The perp-facing user-range routing residual in #46g follows this deferral.

**Revisit trigger:** any of:
1. a cell reaches 80% of the published envelope (8M spot account rows/4M holds or the perp
   position/margin budget);
2. a storage/snapshot incident repeats at the current cell size;
3. a product go-live or multi-region requirement needs more than one cell;
4. the roadmap explicitly schedules the implementation phase.

## Ranked queue (authoritative)

**Priority review (2026-12-17).** Completed families #47–#52, #53a–#53d/#53f, #54-S3/S4/S5,
#57a–#57g, #58, #59, #60a–#60r, #61b–#61i, #62a–#62e, #63a–#63m and #64c–#64f are recorded in
[`docs/HISTORY.md`](./docs/HISTORY.md). The active queue is led by the two lab-ranked P0
live-terminal blockers #64a (order-state freshness/cache coherence) and #64b (pending/HALTED
option lifecycle gating), then the P1 security/rollout/feed/projection/auth gates and the
blocked P1 evidence gates #9/#10. P2 covers the #57 1M-position acceptance rerun, #64g–#64l and
the platform/evidence queue; P3 covers terminal/console polish, enhancements, deferred and
optional work. Options remains the top product track, but no unblocked P2/P3 item precedes an
unblocked P1 item. The 2026-12-17 live terminal reports remain in `reports/` as evidence for
the open #64 items.

**Priority rubric.** `Pri` is the execution priority for the next rounds, not the size of the item
or the strategic weight of its parent:

- **P0** — external-exposure, data-integrity or consensus-safety gate; do not expose the service
  publicly until it is closed.
- **P1** — required for a safe, operable production cell or a committed product slice; schedule in
  the current or next round. Dependency-gated P1 work stays P1 but waits for its parent.
- **P2** — important follow-up, evidence or product-depth work with a working fallback; schedule
  after P1.
- **P3** — optional, deferred by decision, or postponed with user management; revisit only on the
  stated trigger.

A parent can be P0/P1 strategically while its next slice is P2 (for example #46/#46g and
#43/#43c/#43e). A child inherits the parent's priority only when it is on the critical path.

**Execution rule.** P0 preempts everything. Otherwise take the lowest rank whose dependencies are
closed; an item waiting on external hardware or identity evidence does not block a lab-verifiable
item behind it. Do not start a P2/P3 item while an unblocked P1 item is available.

| Rank | Piece | Parent | Pri | Class | Scope | Status | Lab | Notes / sources |
| ---: | ---: | ---: | --- | --- | --- | --- | --- | --- |
| 1 | #64a | #64 | P0 | Trading-UI/State | Order-state freshness, BFF cache coherence and terminal reconciliation (P0-1–P0-3, P1-5) | open | yes | BFF `/api/v1/state` can return a pre-bind/pre-cancel cached snapshot for up to 1 s after an out-of-process dispatcher/ledger mutation; terminal post-write refresh can overwrite newer private-stream patches, so accepted orders stay invisible, cancellations remain, amends keep the old sequence and perp OCO cancels stay pending. Version/invalidate the cache by ledger event/cursor or add `fresh=1` uncached reconciliation; terminal ignores stale snapshots and keeps optimistic `Cancel pending`/`Amend pending` rows (incl. OCO pairs until terminal), polls amend/cancel intents like placement and retries until state matches; regression tests with delayed bind/cache refill. Source: [`terminal-trader-experience`](./reports/2026-12-17-terminal-trader-experience.md) P0-1–P0-3/P1-5. |
| 2 | #64b | #64 | P0 | Options-Risk | Pending/HALTED option contract gating and tradingStatus consistency (TMR-01, OPT2-01, P1-2 residual) | open | yes | Pending expiry tabs remain selectable and arm a quoted, submit-enabled ticket even though the ledger accepts new risk only for `Trading`; `/api/v1/backends` reports `TRADING` for `listed`/PENDING contracts while `/eapi/v1/exchangeInfo`, `/options/v1/chain` and `/options/v1/contract` report `HALTED`; `/options/v1/margin/quote` returns 200 for non-trading contracts. Preserve `tradingStatus` in catalog/ticket, disable or clearly mark non-trading expiry tabs, reject quotes/intents server-side before intent creation, unify status across discovery/contract/chain/backends, add a blocking lifecycle banner and E2E test. Default expiry to the nearest trading series is already fixed in History; this extends #63h metadata. Source: TMR-01, OPT2-01, experience P1-2. |
| 3 | #20a | #20 | P1 | Ops | Automated incompatible-upgrade drill | open | yes | One command for backup/drain/stop/apply/restart/verify/re-enable. #45d's verified bundle/restore and the live #37d matrix are the primitives; #20b/#20c follow. |
| 4 | #13a | #13 | P1 | Feed/Correctness | Aeron image-registration race | open | yes | Concurrent Aeron image registration must be deterministic; the lab has the external-driver IPC/multicast harness. |
| 5 | #7b | #7 | P1 | Security | Restricted/default-deny namespaces and TDengine policy | open | yes | An unlisted namespace must not reach the services; finish the default-deny matrix and add the TDengine policy, paired with #7c. |
| 6 | #7c | #7 | P1 | Security | Namespace-scoped bridge/backup RBAC | open | yes | Bridge/backup tokens must not read unrelated namespaces; namespace-scoped RBAC plus a negative probe. |
| 7 | #38a | #38 | P1 | Scale/Projection | PostgreSQL schema and projector checkpoint | open | partial | Schema/migrations plus projector batch and checkpoint; committed ledger batches project exactly once. Full production verification remains a gate. |
| 8 | #40a | #40 | P1 | Security | Ledger service mTLS/auth and permission bits | open | partial | Service-to-service authorization for submit/settle/read/admin; every ledger API rejects an unpermitted caller. |
| 9 | #9 | — | P1 | Ops | Backup, registry and storage close-out | blocked here | no | Remaining: real object-storage cycle, real registry/digest pull and CSI snapshot drill. Local PVC, `docker save`/`load` and signed CRD drill are in History. |
| 10 | #10 | — | P1 | Evidence | Multi-host fabric and bare-metal evidence | blocked here | no | Remaining: second host, Linux four-voter read/write and lease A/B, real clock drift, Aeron multicast, cgroup v2 isolation and pinned bare-metal workflow. E08 forced fallback is in History. |
| 11 | #57 | #57 | P2 | Options-Evidence | Options 1M-position/snapshot acceptance rerun and acceptance table | open | yes | Implementation #57a–#57g is complete; rerun the published acceptance matrix at 100k/1M positions across 100+ contracts: leader apply/read p99, lock wait, risk sweep time, BFF cold-cache latency, snapshot duration and worker-roll recovery. This is the last options close-out evidence item. |
| 12 | #64g | #64 | P2 | Options-UI | Options chain/ticket first-use selection, price seeding and reduce-only close UX (P1-1, TMR-05, OPT2-04, P2-1/P2-2) | open | yes | First load/deep link seeds `Limit price 0` from zero catalog rows and stays disabled, selects an off-ATM strike and shows contradictory `mark live`/`Mark is stale`; "All" expiry/Around-ATM window shows only the first expiry's 21 strikes despite claiming all expiries; reduce-only close leaves a 4 s quote 400 loop after the position closes and presents opening-short margin fields for a reduce-only quote. Treat `<=0` as unset, defer/re-center initial selection until live underlying mark or user edit, seed from first live ask/mark and keep synced until edited, derive staleness from the same stream, apply the Around-ATM window per expiry or group/cap all-expiry rows, stop/clear quote after close, label reduce-only quotes `no new margin`, clear stale result/seed banners. Source: experience P1-1/P2-1/P2-2, TMR-05, OPT2-04. |
| 13 | #64h | #64 | P2 | Trading-UI/Mobile | Responsive/mobile layout, desktop clipping and touch targets (TMR-06, OPT2-06, P2-6/P2-11) | open | yes | Desktop 1440 assets/book/wallet tables clip columns; mobile spot/perp ticket starts ~1,600–1,800 px down with no sticky Trade bar, order table truncates seq/side/price, options chain is 860 px calls-only inside a 380 px scroller, bottom tabs scroll 550 px and the fixed Trade FAB overlaps Exercise history/Transactions; mobile spot header drops BBO stats; OI columns show 0/0. Add compact calls/puts mobile chain with pinned strike, sticky Trade bar, card/scrollable order rows, move/reserve space for FAB, compact mobile BBO line, 44×44 touch targets, desktop fit, and Playwright viewport/no-overlap assertions. Source: TMR-06, OPT2-06, experience P2-6/P2-11. |
| 14 | #64i | #64 | P2 | Trading-UI/Format | Greeks units, health/risk record display, precision, debug/copy cleanup (P2-9, TMR-11, OPT2-07) | open | yes | Greeks show raw per-contract values (`Δ 44.99`) instead of Binance-style decimals/per-share or explicit per-contract ×100 labels; funded accounts without a risk record show `Free margin —`/`Health —`/`No options margin record yet`; `n/a` vs `—` inconsistent; raw engine debug stream remains visible with Debug off; ticket `Avbl` renders 18-dp ledger dust; internal target ids/lowercase symbols leak into notifications/copy; history shows loaded 50 rather than total/recent label. Normalize/label Greeks with toggle, explain or derive funded-account risk display, compact exact formatting with full tooltip, hide raw stream unless Debug on, map symbols, clear result banners on seed/contract change, label loaded/total counts. Source: experience P2-9, TMR-11, OPT2-07. |
| 15 | #64j | #64 | P2 | Trading-UI/Session | Session persistence, multi-tab inactive state, build-reload notice and query-string hygiene (P1-4/P2-5/P2-12) | open | yes | Reload resets user id to 1, `watchForNewBuild` auto-reloads and resets the active user mid-session, options query params (`underlying/contract/expiry`) linger in spot/wallet URLs, and a second spot/perp/wallet tab renders an inert empty workspace with no explanation (options has the placeholder only). Persist user/symbol/view/filters in localStorage/sessionStorage or URL, strip view-specific params when leaving options, show an explicit build-update Reload notice instead of silent auto-reload, preserve session across reloads, and gate the workspace or show a clear "live in another tab" / Use here takeover notice without interactive placeholder tickets/default user 1. Source: experience P1-4/P2-5/P2-12. |
| 16 | #64k | #64 | P2 | Trading-UI/Push | Wallet/options polling cadence and live transfer/margin status (P2-4/P2-10) | open | yes | Wallet still polls `/api/v1/assets`, `/api/v1/wallet/transfers` and depth-1 state every 3 s; options polls spot USD assets every 5 s and background margin quote every 4 s; transfer notice/card/margin panel stay Pending or stale after backend completion. Push or adaptively poll spot/options balances/transfers, reuse private streams, refresh affected assets on transfer completion, update notice/panel from live state, make margin quotes on-demand with submit-time stale-risk retry. Source: experience P2-4/P2-10. |
| 17 | #64l | #64 | P2 | Perp-Data | Perp open-order freeze/IM economics projection (TMR-07) | open | yes | Perp `/api/v1/state` orders return `economics: null`, so the Orders table Freeze column is `—` for every resting order while account held is ~888 USDT. Populate per-order freeze/IM economics in the state projection (or hide the column with account-held tooltip) and add an API test for perp resting-order economics. Source: TMR-07. |
| 18 | #33 | — | P2 | Functional | Aeron leadership-scoped publication lifecycle | open | yes | Close idle publications on leadership loss; embedded-driver test. Real multi-host fabric remains under #10. Source: `MARKET_DATA_PLAN` U10; 2026-12-01 plan review. |
| 19 | #31 | — | P2 | Func/Sec | Archive/replay durability and trade-ID bounds | open | yes | MDS-S03/S04. Object/PVC retention and checksums, replay through the assembler, archive fsync/rotation semantics and collision-free public trade IDs. |
| 20 | #25 | — | P2 | Functional | Ordered pre-trade rule pipeline | open | yes | Typed first-failure-wins halt/blacklist/notional/flow/cancel-ratio/STP policy outside the stateless desk and matching core. |
| 21 | #17 | — | P2 | Functional | Archive importer, reconciler and gap-gated reads | open | yes | `docs/HISTORICAL_BARS.md` P2: checksummed import, source reconciliation, audited revisions and `409` over known holes. |
| 22 | #62f | #62 | P2 | Ops | Worker reconnect and ledger-roll resilience | open | yes | Improve perp/spot worker and order-BFF leader/endpoint rediscovery and reconnect backoff during rolling updates (transient connection-refused warnings during the 22:51Z perp voter roll; the BFF gRPC channel hung after the ledger pod roll until the pod was restarted because a dead HTTP/2 connection was not detected); add keepalive/timeout reconnect and reduce warning noise; verify no dropped intents/settlements or stale terminal/BFF state across ledger/BFF/options-worker/pricer rolls (pricer degraded serving is #62e, History); investigate why the old perp voter entered backoff/startup failure before replacement. |
| 23 | #26 | — | P2 | Evidence | Raft acceptance evidence and scenario fidelity | open | yes | `docs/RAFT_EDGE_CASE_TEST_MATRIX.md` §6: isolated runs, `--test-threads=4`, ten-repeat P1 runs and recovery p50/p99. Decide whether E02 needs a live partition, E06 a real binary and E20 a process grid. |
| 24 | #62h | #62 | P2 | Evidence | Resilience fault-injection and recovery soak suite | open | yes | Scripted OrbStack drills for TDengine unavailable/memory pressure, stale or lost external quote feed, BFF health/probe load, ledger voter roll and ingestor restart; add the 2026-12-17 options chain 503/pricer-outage/stale-underlying drill asserting bounded terminal request fanout, REST/last-good fallback and recovery; assert no silent data loss, bounded logs and clean alerts. Overlaps #18a/#18b, #64c. |
| 25 | #62g | #62 | P2 | Observability | Resilience metrics, alerts and manager degradation truth | partial | yes | Prometheus alerts and component metrics already cover bridge/market-data/operator/ledgers/archive/line growth, and pricer/ingestor/options workers expose counters. Remaining: alerts/panels for quarantine age, history lag/dropped events/bar gaps, BFF probe failures/restarts, pricer source errors/index-feed restarts/stale underlying-mark age and chain 503/fallback request rate, missing-mark warning throttling, worker reconnect failures and terminal data-health/degraded banner state; surface degraded components in manager health instead of green counts; restore the scaled-zero observability stack first. Overlaps #15/#61m/#64c (live-symbol UI in #61e History). |
| 26 | #15 | — | P2 | Ops/Perf | Observability integration | open | yes | Remaining: Grafana panels/alerts and manager status for queue bytes, encode CPU, close/decode/source-loss/history counters; restore the scaled-zero `match-observability` stack first. Metric emission/Prometheus exposure are in History. |
| 27 | #24 | — | P2 | Performance | CRD scale and soak | open | yes | Thousands of symbols/CRs, status churn, API-server/etcd size, informer memory and workqueue latency. |
| 28 | #61j | #61 | P2 | Ops-Console | Error contract and scoped validation feedback (OPS-11) | partial | yes | Shared `ErrorBody`/`ApiError` now carries `requestId` and `issues` and validation failures use `validation_failed`. Remaining: wrap Axum extractor/query/body/content-type rejections and 404/405 in the same JSON envelope, scope `create_empty_shard` validation to the candidate, and render expandable field-level issues in GUI. Review OPS-11. |
| 29 | #61k | #61 | P2 | Ops-Console | GUI live refresh and deep-link routing (OPS-12) | partial | yes | `marketdata-live`/`marketdata-plan` hash/query deep links and the quickstart terminal fallback link are implemented. Remaining: include options in the live-refresh tick and show the quickstart order-desk front-door hint when no ingress is configured. Review OPS-12. |
| 30 | #61l | #61 | P2 | Ops-Console | GUI list scaling, grouping and data presentation (OPS-13) | open | yes | Server-side paging/filter/search/grouping (contracts by expiry, symbols by state/family), remove the bogus spot-ledger discovery line, surface chain/conditions and avoid whole-table rerenders; add global search palette. Review OPS-13. |
| 31 | #61m | #61 | P2 | Ops-Console | Health, operator lease/watch and validation observability (OPS-14) | open | yes | Readiness covering K8s API/CRD watch/operator lease/heartbeat/last reconcile/backup freshness, expose operator metrics service/links, clickable validation drawer and conditions/observedGeneration/log views. Review OPS-14. |
| 32 | #61n | #61 | P2 | Ops-Console | Manager API concurrency, idempotency and preconditions (OPS-15) | open | yes | Add Idempotency-Key + operation resources/SSE, resourceVersion preconditions, transactional/batched persistence and typed K8s 409/422 mapping; concurrent-operator tests. Review OPS-15. |
| 33 | #61o | #61 | P2 | Ops-Console | Lifecycle completeness for all resource families (OPS-10) | open | yes | Add schema-driven create/edit/scale/plan/delete forms (or guarded YAML/CR diff editor) and missing update/delete endpoints with validation and audit for every service family. Review OPS-10. |
| 34 | #13b | — | P2 | Feed/Evidence | Single-node multi-subscriber behavior | open | yes | Done when two subscribers on one node receive identical frames under load. Source: #13. |
| 35 | #41c | — | P2 | Performance | Ledger zero-copy codec, buffer pool and dedicated runtime | open | yes | Done when measured against the current baseline; bench first and keep the shared ledger-kit wire shape. |
| 36 | #18c | — | P2 | Feed/Evidence | Real NATS/Aeron ingestion under load | open | yes | Done when both transports pass the same fan-out shape. NATS HA cluster (#8) and local soak (#18a) are complete. |
| 37 | #46a | #46 | P2 | Perp-Design | Perpetual design decision sign-off and capacity budget | open | yes | D1/D2/D4/D6/D8/D11/D18/D21 are decided/recorded; sign off remaining D3, D5, D7, D9, D10, D12–D17 and D19–D20 (one-way vs hedge, collateral, linear/inverse, funding, liquidation/insurance/ADL, leverage tiers, reduce-only, routing details, performance target, independent rollout, fees, chart of accounts, portfolio margin, compliance postponed, API scope), publish the capacity budget and version the v1 contract spec. See `docs/perp/PERPETUAL_DESIGN.md`. |
| 38 | #12 | — | P2 | Deferred | Gateway integration | deferred by decision | partial | `docs/GATEWAY_ROUTING.md`: activate only for a secured public edge, a second non-Rust client or automated cutover. Keep keyed retries and typed leader redirects; do not build A/F speculatively. P1 when the public-edge trigger fires. |
| 39 | #29 | — | P3 | Security | Lab-only hardening | open | yes | Root/iptables removal and ingress-nginx Secret scope; keep out of production overlays. |
| 40 | #27 | — | P3 | Performance | Deferred performance experiments | open | yes | F4b/F6/F7/F8 and A4/B3/B4. Bench first; do not repeat the reverted inline fill buffer, arena allocator, or losing bucket/sorted-vector prototypes without a new measured hypothesis. |
| 41 | #28 | — | P3 | Docs | GUI, automation, federation and operator runbooks | open | partial | Remaining order-system forms/actions, migration forms, filters/pagination/diffs/SSE, CLI/OpenAPI/admission surface, multi-cell projection and capacity/DR troubleshooting docs. |
| 42 | #30 | — | P3 | Optional | Engine optional work | open | partial | Remaining: wire negotiation, config exposure, benchmarks/callbacks, transport experiments, backpressure, async-WAL productionization, binary/ITCH/compressed payloads and genuinely required product extensions. |
| 43 | #60s | #60 | P3 | Trading-UI | Terminal enhancement suite: charting, analytics, order types, MM workflows and options combos | open | partial | Terminal review Phase 3 enhancements plus the 2026-12-17 report backlogs: indicators/drawings/alerts/multi-layout/compare, depth/heatmap and deeper book levels/grouping presets/show-more levels/cumulative Total-vs-Notional labels/sticky mobile ladder, trade analytics, one-click trading/keyboard submit, order-type parity (STP, trailing, peg, market-to-limit, spot OCO, last-price perp triggers/STOP_MARKET/TAKE_PROFIT_MARKET, GTD presets; align ticket support with advertised exchangeInfo types), position management (partial/limit close, inline TP/SL edit, per-position margin, realized PnL, leverage/margin-mode edit, reduce-only prefill; options partial close/manual exercise when supported), options strategy batch-leg execution/combos, chain-row amend/cancel hover actions, watchlist/favourite strikes, cross-expiry all view, Greeks toggle/normalization, payoff/exercise/close-at-expiry hints, recent trades/book-depth aggregation, direct contract search, richer history filters/export, expiry countdown/auto-switch/settled history, wallet valuation/hide-zero/copy IDs/export-import/direct perp↔options route progress/optional deposits-withdrawals, per-user/target notification buckets, browser notification/webhook, MM alert grouping/mute/fill-size thresholds/sound coalescing, session/build-update persistence, chart a11y alternatives, MM bulk cancel/select/flatten, quote controls (post-only default, bps offset, mass amend, pause quoting), risk dashboard (net Greeks by expiry, aggregate margin/free collateral/stress loss), mobile bottom dock/card rows/calls-puts toggle/landscape; fee-tier preview and localization. The analysis-only strategy builder and IV smile/wireframe (UI-4) are complete in History. [2026-12-17 reports](./reports). |
| 44 | #63n | #63 | P3 | Optional | BFF and market-data enhancement suite | open | partial | Landed lab slice: all-market `!miniTicker@arr`/`!ticker@arr` arrays, configured wider kline intervals advertised/accepted on WS, read-only `/fapi/v1/positionRisk` with liquidation/ADL fields, additive batched `optionMarkPrice@batch` streaming (terminal prefers it when advertised) and e-less `bookTicker` client recognition (#64c, History). Remaining optional slices: WebSocket trading API, OCO/order lists, MMP, portfolio/SPAN margin views (coordinate #46a D19), richer options risk analytics and full Binance SDK auth/signing (postponed under #37g/#1b), plus 2026-12-17 report protocol backlog: deeper depth defaults, ETag/304 adoption for discovery/chain polling and options-mark history analytics. Source: interface review §5; live-terminal reports. |
| 45 | #64m | #64 | P3 | Trading-UI/A11y | Terminal keyboard/accessibility semantics (TMR-10, OPT2-08) | open | yes | Options chain clickable `<td>` price cells lack tab semantics, row shortcuts only target the call row and keyboard users cannot select puts or a specific bid/ask; workspace/bottom/orders/interval tablists lack `role=tab`/`aria-selected`; small 8.5–10 px text and 19–23 px mobile targets; charts/canvas lack keyboard summaries; ensure color is not the only buy/sell cue; focus restoration for mobile sheet/notification popover and aria-live fill/cancel announcements needed. Make cells focusable buttons/grid with arrow nav and put/call shortcuts, add tab semantics/focus mgmt, raise minimum text/target sizes, chart alternative summaries, and test with keyboard/screen reader. Source: TMR-10, OPT2-08, experience P2-6/enhancement 11. |
| 46 | #64n | #64 | P3 | Trading-UI/History | Spot/perp trade-history chronological ordering (TMR-09) | open | yes | `/api/v3/myTrades` returns order matches in descending trade-id order across mixed timestamps and the terminal renders as received; sort by time descending or return a time cursor on the BFF, with tests covering mixed timestamps. Source: TMR-09. |
| 47 | #61p | #61 | P3 | Ops-Console | Console proxy depth: /ready, metrics summary, pod selection, action-log shipping (OPS-16) | open | yes | Expose selected read-only `/ready`/metrics summaries through the proxy, ship persisted console action logs to an external sink, allow pod selection per process and tighten per-kind whitelists. Review OPS-16. |
| 48 | #61q | #61 | P3 | Ops-Console | Control-plane accessibility, focus and dialog semantics (OPS-17) | open | yes | Role=dialog/aria-modal/focus trap+restore for modals, fix nav aria semantics, add reduced-motion support, wrap tables and improve small-screen behavior. Review OPS-17. |
| 49 | #61r | #61 | P3 | Ops-Console | Operator workflow enhancements (OPS-18) | open | yes | Cell overview/health wall, global search/filter, bulk guarded actions with per-item results, change history/rollback, config diff, secret-reference preflight and SSE live updates. Review OPS-18. |
| 50 | #64o | #64 | P3 | Ops/Demo | Quickstart demo simulator user-ID isolation and clean-demo-user documentation (P1-3) | open | yes | External `liquidity-rs` simulators use user 1/2/3 and `recover_stale_orders` cancels open orders for `SIM_USER_ID`, so default demo user 1 sees bot orders cancelled/amended and flooded notifications; move simulators to dedicated IDs (e.g. 9001–9003), scope stale-order recovery to bot client ids, reserve 1–4 for traders and document a clean demo user. External repo change plus quickstart seed/docs note. Source: experience P1-3. |
| 51 | #34 | — | P3 | Deferred | Bar quote volume and wire v8 (U9 residual) | deferred by decision | yes | `BarRecord` has no `quote_volume`; the service derives kline `q` from trades. The wire is already v7, so adding `q` is a v8 break requiring a coordinated engine/service rollout. Revisit when a native consumer needs `q` or at the next wire break. Source: `MARKET_DATA_PLAN` U9; 2026-12-01 plan review. |
| 52 | #32 | — | P3 | Optional | Optional Aeron profiles | blocked on benchmark | no | Only if NATS misses the latency target and multi-node CNI/VPC tests pass. |

The table is **2 P0 (lab-ranked), 8 P1 (6 active/partial, 2 blocked here), 28 P2 (27
active/partial, 1 deferred by decision) and 14 P3** items. #64c/#64d/#64e/#64f and all other
completed slices listed above are in History; #61j/#61k and #62g are partial and their notes list
only the remaining work. Ranked rows point at the Round-sized work breakdown below for active
pieces, and at the 2026-12-17 reports for the open #64 items.

Behind them, once their dependencies land: **#20b/#20c** (P1) after #20a; **#38b–#38e** (P1) after
#38a; **#40c** (P1) after #40a; **#39c** (P1) after #38. #46g compliance is P3 postponed.
The remaining P3 slices not separately ranked are #53e (direct-etcd billboard deferral) and the
deferred ledger-scale implementation #43c/#43e.

**Production gates (not lab-ranked):** #1a/#1c/#1d/#1e are P0 internal identity/TLS, browser and
secret hardening; #61a (OPS-01) joins them for manager/console OIDC+RBAC+TLS, session/CSRF and
authenticated actor attribution (overlaps #1a/#1c/#1d/#1e; #1c's lab-ready abuse probes can run in
the security round while its console-proxy auth waits for the postponed #1b). The blocked P1
evidence gates #9/#10 (object storage/CSI and a second host) and trigger-gated #12 (P2, P1 when
the public-edge trigger fires) are ranked in the table but stay parked until their external
conditions exist. #8's three-pod NATS cluster is complete (History), removing the lab SPOF;
service identity/mTLS follows #1a. #38a/#40a are P1 and ranked in the active queue because a
meaningful subset is reproducible. User-facing auth (#1b), signed API (#37g), withdrawals (#40b)
and the multi-host TLS run (#18d) are P3 sequencing, postponed with user management; #18d's
severity remains P1 when it returns.

### Active work breakdown

Parent items with open, partial or deferred pieces. Completed slices are in
[`docs/HISTORY.md`](./docs/HISTORY.md); the ranked table remains authoritative for order.

**#1 — production authentication and authorization (P0; user-facing auth postponed)**
User-facing authentication (#1b) is postponed until a user-management system exists. Internal
service identity/TLS, browser hardening, secret management and operator approvals do not require
user accounts and stay queued.

- **#1a (P0; open)** — Internal identity/TLS for engine HTTP/gRPC, ledger API/Raft, BFF and market-data services, including certificate issuance and rotation. Done when a lab run rejects unauthenticated peers and a rotation drill keeps traffic healthy.
- **#1b (postponed — P3 until user management)** — Per-route permission bits, session-bound `user_id`, and test/live isolation (`409`). Done when every mutating route checks a scoped permission and cross-cell/test-live requests fail closed. Revisit with #37g/#40b.
- **#1c (P0; open, overlaps #14)** — Console/desk browser hardening: CSP, nonce CSRF, redirect/URL policy, long-poll admission and console-proxy auth. The console-proxy auth dependency is #1b and postponed; the CSP/CSRF/redirect/admission probes remain. Done when the abuse probes pass.
- **#1d (P0; open)** — Secret management and transport TLS for TDengine, Grafana, NATS and backup credentials. Done when no manifest contains a literal credential and a rotation drill succeeds.
- **#1e (P0; open)** — Destructive-action approvals and audit for transfer-leader, snapshot, purge-log, rebind, cancel-intent and quarantine. Done when the audit chain verifies and approval/denial paths are tested.

**#46 — perpetual markets and position management (P0 strategic priority)**
Perpetual V1 and the #46g P2 product-depth residual (per-cell read budgets) are landed (History);
the remaining #46 work is the design gate #46a, user-range routing (deferred with #43e), D19
portfolio margin (P3) and compliance/KYC residuals (postponed with user management). #46c's
external-oracle evidence remains lab-limited.

- **#46a (P2; open, design; D1, D2, D4, D6, D8, D11, D18 and D21 decided/recorded)** — D1 is settled: separate perp ledger + bridge. D2 is settled: isolated margin v1; cross/portfolio margin is a later phase tracked with D19. D4, D6 and D8 are recorded at MVP scope (mark, funding, liquidation/insurance/ADL). D11 is settled: user-range sharding aligned with the spot/order-system shards, engine per symbol. D21 is settled: one cell v1 with the sequence→cell router and cross-cell postings for sharding (implemented). D18 is settled: an idempotent bridge worker with a durable transfer table in the perp ledger and the existing spot `Deposit`/`Withdraw` primitives (implemented). Sign off the remaining [`PERPETUAL_DESIGN.md`](./docs/perp/PERPETUAL_DESIGN.md) decisions D3–D10, D12–D17 and D19–D20: one-way vs hedge, collateral, linear/inverse, oracle/mark and mark transport/WAL budget (D20), funding, liquidation/insurance/ADL, leverage tiers, reduce-only, perp shard routing details, performance target, independent wire/snapshot rollout, fees, chart of accounts, cross-product margin, compliance (postponed with user management) and API scope. The scale audit for thousands of symbols and ~1M positions is [`docs/perp/PERPETUAL_SCALE_AUDIT.md`](./docs/perp/PERPETUAL_SCALE_AUDIT.md); the competitive review is [`docs/perp/PERPETUAL_INDUSTRY_NOTES.md`](./docs/perp/PERPETUAL_INDUSTRY_NOTES.md), and its practices (three-reference mark, price bands, grouped insurance, incremental liquidation, portfolio-margin gap) are folded into the design. Done when the decisions are recorded, the capacity budget is published, and the v1 contract spec is versioned.

- **Later margin phases (P3; deferred)** — D2 is isolated v1. Cross margin and portfolio margin
  (D19) are deliberately deferred; revisit after the isolated perp market, bridge and liquidation
  path are proven. Do not add cross-margin fields to the v1 wire/snapshot. See
  [`docs/perp/LIQUIDATION_AND_FUNDING.md`](./docs/perp/LIQUIDATION_AND_FUNDING.md).
- **#46g (P2 residual complete; D19/routing/compliance deferred)** — Leader-aware routing,
  three-voter HA, cross-cell router, per-cell budgets and P2 read budgets are landed (History);
  portfolio margin (D19), user-range routing (D11, deferred with #43e) and compliance remain
  deferred/postponed.

**Options V1 (#47–#56 complete; #57 acceptance rerun remains)**
The ledger, discovery (#47 D0–D4), pricer/risk (#48), BFF/Binance REST (#49), expiry/risk workers
(#50), control plane/family shard/listing lifecycle (#51–#52), supervisors (#54), daily chain
(#56), WebSocket surface (#49c), #53a–#53d/#53f Billboard read model, #57a–#57g performance
slices and #58 audit follow-ups are landed (History). The remaining options evidence item is the
#57 1M-position/snapshot acceptance rerun. The #53e direct-etcd billboard and multi-book engine
grouping remain deferred alternatives. Current contracts live in
[`docs/options/README.md`](./docs/options/README.md).

**#64 — live terminal trader/market-maker review follow-ups (P0/P1/P2/P3; 2026-12-17 reports)**
Three read-only live reports were triaged on 2026-12-17 and consolidated across #64a–#64o:
[`reports/2026-12-17-terminal-trader-experience.md`](./reports/2026-12-17-terminal-trader-experience.md),
[`reports/2026-12-17-live-terminal-mm-trader-review.md`](./reports/2026-12-17-live-terminal-mm-trader-review.md)
and [`reports/2026-12-17-options-terminal-rereview.md`](./reports/2026-12-17-options-terminal-rereview.md).
#64c–#64f are complete (History); the open items below remain. Environment noise (pod rolls/503
bursts, test-account limits, simulator IDs) is out of scope except #64o; the multi-leg strategy
workspace is analysis-only by design (enhancement #60s).

- **#64a (P0; open)** — Residual of #60c–#60e order-state isolation — order-state freshness, BFF
  cache coherence and terminal reconciliation: fix
  the 1 s per-`(depth,user)` `/api/v1/state` cache so out-of-process dispatcher binds/cancels/amends
  invalidate or version it (event/cursor key, `fresh=1`/`no_cache` post-write read or event-driven
  invalidation); version snapshots with cursor/log index and drop stale responses; never let an
  eager post-write state read overwrite newer private-stream execution reports; keep optimistic
  pending rows for place/cancel/amend (and both OCO legs until terminal), poll amend/cancel intents
  like placement, and retry a fresh state read until the expected sequence/price/terminal state is
  present. Regression tests with delayed dispatcher bind and immediate cache refill covering
  spot/perp place/cancel/amend and OCO cancel. Source: experience P0-1–P0-3/P1-5.
- **#64b (P0; open)** — Pending/HALTED option contract gating and `tradingStatus` consistency:
  preserve `status`/`tradingStatus`/cutoff metadata from `exchangeInfo` into catalog/ticket rows;
  disable or clearly badge non-trading expiry tabs and never arm/submit a ticket for a
  `PENDING`/`HALTED`/non-`Trading` contract; reject `/options/v1/margin/quote` and BFF order entry
  before intent creation; make `/api/v1/backends`, `/eapi/v1/exchangeInfo`, `/options/v1/contract`,
  `/options/v1/chain` and margin quote agree by using the contract spec/ledger gate; show a blocking
  lifecycle banner and add E2E coverage selecting a pending expiry. Default expiry is already the
  nearest trading series; extends #63h. Source: TMR-01, OPT2-01, experience P1-2.
- **#64g (P2; open)** — Options chain/ticket first-use seeding, ATM/All-expiry selection and
  reduce-only close UX (extends #60l/#60m): treat zero/empty price as unset, wait for live underlying mark/quote or
  re-center to ATM while untouched, seed from the first positive live ask/mark and keep synced
  until user edit, derive staleness from the same stream (no contradictory `mark live`/`Mark is
  stale`), apply the Around-ATM window per expiry or group/cap all-expiry rows so the "All" expiry
  tab actually exposes every expiry, stop/clear the reduce-only quote poll after close (no 4 s 400
  loop), present reduce-only quotes as no new margin, and clear stale result/seed banners on
  contract/expiry changes. Source: experience P1-1/P2-1/P2-2, TMR-05, OPT2-04.
- **#64h (P2; open)** — Responsive/mobile layout, desktop clipping and touch targets: fix 1440 px
  assets/book/wallet table clipping and wrapping; add compact calls/puts mobile options chain with
  pinned strike, sticky spot/perp Trade bar/ticket access, card/scrollable order rows (no truncated
  seq/side/price), reserve space/move the options Trade FAB off Exercise history/Transactions tabs,
  compact mobile spot BBO header, 44×44 touch targets, deeper book levels and Playwright
  viewport/no-overlap assertions. Source: TMR-06, OPT2-06, experience P2-6/P2-11.
- **#64i (P2; open)** — Terminal display/precision/Greeks/risk/copy cleanup: normalize Greeks to
  Binance-style decimals or label per-contract ×100 with a toggle; explain/derive funded-account
  free margin and health when no risk checkpoint exists (and keep risk panel synced after first
  fill); consistent `—` vs `n/a`; compact ticket `Avbl` with exact tooltip and history loaded/total
  labels; hide raw engine debug stream unless Debug on; map internal symbols/lowercase ids; clear
  result banners on seed/contract change; verify OI values display. Source: experience P2-9,
  TMR-11, OPT2-07.
- **#64j (P2; open)** — Session persistence, multi-tab inactive state, build-reload notice and
  query-string hygiene: persist user id/symbol/view/filters in localStorage/sessionStorage or URL,
  strip options query params when leaving the options view, show an explicit build-update Reload
  notice that preserves the session instead of `watchForNewBuild` silently reloading and resetting
  the user, and gate the spot/perp/wallet workspace when a second tab is inactive (or show a clear
  "Terminal is live in another tab" + Use here takeover) instead of an inert workspace with an
  interactive placeholder ticket and default user 1. Source: experience P1-4/P2-5/P2-12.
- **#64k (P2; open)** — Wallet/options polling cadence and live transfer/margin status: push or
  adaptively poll spot/options balances, transfers and positions over private streams instead of
  3 s REST polling; avoid 5 s spot-asset polls and 4 s background margin quotes on options (on-demand
  quote plus submit-time stale-risk retry); refresh affected assets and update transfer notice/
  margin panel on completion transition instead of lagging Pending/stale state. Source:
  experience P2-4/P2-10.
- **#64l (P2; open)** — Perp open-order freeze/IM economics projection: populate per-order
  `economics`/freeze/IM in perp state/order projections (or hide the Freeze column with account
  held tooltip) and add an API test; observed `economics: null` for every resting perp order.
  Source: TMR-07.
- **#64m (P3; open)** — Terminal keyboard/accessibility semantics: make options chain price cells
  focusable buttons/grid cells with arrow navigation and put/call shortcuts; add `role=tab`/
  `aria-selected`/`aria-controls` to workspace/bottom/orders/interval tablists; restore focus for
  mobile sheet/notification popover; raise minimum text/touch sizes; provide chart/canvas
  keyboard/screen-reader summaries; ensure color is not the only buy/sell cue; announce fills/
  cancels in aria-live. Source: TMR-10, OPT2-08, experience P2-6/enhancement 11.
- **#64n (P3; open)** — Spot/perp trade-history chronological ordering: `/api/v3/myTrades` returns
  descending trade-id order across mixed timestamps; sort by time descending or add a BFF time
  cursor, with ordering tests. Source: TMR-09.
- **#64o (P3; open)** — Quickstart demo simulator user-ID isolation and clean-demo-user docs:
  external `liquidity-rs` bots use user 1/2/3 and `recover_stale_orders` cancels open orders for
  `SIM_USER_ID`; move bots to dedicated IDs (e.g. 9001–9003), scope stale-order recovery to bot
  client ids, reserve 1–4 for traders and document a clean demo user in this repo's quickstart
  docs/seeding. Source: experience P1-3.

**#61 — control-plane operator review follow-ups (P0/P1/P2/P3; [`docs/CONTROL_PLANE_OPERATOR_REVIEW.md`](./docs/CONTROL_PLANE_OPERATOR_REVIEW.md))**
The 2026-12-15 technical-operator review filed `OPS-01`–`OPS-18`. `OPS-02`–`OPS-09` are complete
in History (#61b–#61i); the review document is now an open-items reference for the remaining
pieces below. #61a is the production authentication gate; #61j–#61r are lab-verifiable follow-ups.

- **#61a (P0; open, overlaps #1a/#1c/#1d/#1e; production gate not lab-ranked)** — OPS-01: OIDC+PKCE/RBAC/TLS, session+CSRF, internal-only listener and authenticated actor attribution for manager and console actions.
- **#61b–#61i (P1; complete 2026-12-17, History)** — OPS-02 live CR-status leader/console targeting; OPS-04 console proxy URL rewrite across quote styles/backticks/relative paths; OPS-05 reserved supervisor shard no-workload render and no-PVC drop cleanup; OPS-06 market-data live-symbol quarantines/counters/partial errors/subscribers/pseudo-stream labeling/search/filter/pagination; OPS-07 durable complete audit; OPS-08 backup/DR visibility by kind+name for shards and spot/perp/options ledgers with quickstart warning; OPS-09 unified destructive-action guards, CRD simulate gating, guarded option-ledger delete/pause and ledger/terminal rollback; OPS-03 live observation-backed plans/dry-run diff and dynamic market-data symbol counts.
- **#61j (P2; partial)** — OPS-11: shared `ErrorBody`/`ApiError` with requestId/issues and validation_failed exists; remaining are JSON envelopes for Axum extractor/query/body/405 paths, scoped candidate validation and GUI field-level feedback.
- **#61k (P2; partial)** — OPS-12: `marketdata-live`/`marketdata-plan` deep links and the quickstart terminal fallback link are landed; remaining are the options live-refresh branch and an order-desk quickstart front-door hint.
- **#61l (P2; open)** — OPS-13: paged/filterable/grouped lists, remove bogus spot-ledger discovery line, surface chain/conditions and add global search.
- **#61m (P2; open)** — OPS-14: health/readiness covering K8s API/watch/operator lease/heartbeat/reconcile/backup freshness; metrics links; validation drawer and conditions/log views.
- **#61n (P2; open)** — OPS-15: Idempotency-Key/operation resources/SSE, resourceVersion preconditions, transactional CRD persistence and typed conflict errors.
- **#61o (P2; open)** — OPS-10: schema-driven create/edit/scale/plan/delete forms or guarded YAML editor plus missing update/delete endpoints for all resource families.
- **#61p (P3; open)** — OPS-16: proxy `/ready`/metrics summaries, pod selection, shipping persisted console action logs to an external sink and tightening per-kind whitelists.
- **#61q (P3; open)** — OPS-17: dialog role/aria-modal/focus trap, nav aria semantics, reduced motion, table wrappers and responsive polish.
- **#61r (P3; open)** — OPS-18: cell health wall, global search/filter, bulk guarded actions, change history/rollback, config diff, secret preflight and SSE updates.

**#62 — runtime resilience and degradation follow-ups (P0/P1/P2; OrbStack health sweep 2026-12-15)**
The 2026-12-15 `match-quickstart` health sweep opened #62a–#62h. #62a–#62e (history writer/TDengine
resilience, quarantine recovery, spot ingestion hardening, BFF health/availability and options
pricer/index-feed dependency resilience) are complete in History; the open/partial residuals are:

- **#62f (P2; open)** — Worker reconnect and ledger-roll resilience: improve perp/spot worker and order-BFF leader/endpoint rediscovery and reconnect backoff during rolling updates (transient connection-refused warnings during the 22:51Z perp voter roll; the BFF gRPC channel hung after the ledger pod roll until the pod was restarted because a dead HTTP/2 connection was not detected); add keepalive/timeout reconnect and reduce warning noise; verify no dropped intents/settlements or stale terminal/BFF state across ledger/BFF/options-worker/pricer rolls (pricer degraded serving is #62e, History); investigate why the old perp voter entered backoff/startup failure before replacement.
- **#62g (P2; partial, overlaps #15/#61m/#64c; live-symbol UI in #61e History)** — Resilience metrics, alerts and manager degradation truth: Prometheus alerts/component metrics exist for bridge, market-data, operator, ledgers, archives and pricer/ingestor/options workers; remaining are alerts/panels for quarantine age, history lag/dropped events/bar gaps, BFF probe failures/restarts, pricer source errors/index-feed restarts/stale underlying-mark age and chain 503/fallback request rate, missing-mark warning throttling, worker reconnect failures and terminal data-health/degraded banner state, manager health degradation truth, and restoring the scaled-zero observability stack.
- **#62h (P2; open, overlaps #18a/#18b, #64c)** — Resilience fault-injection and recovery soak suite: scripted OrbStack drills for TDengine unavailable/memory pressure, stale or lost external quote feed, BFF health/probe load, ledger voter roll and ingestor restart; add the 2026-12-17 options chain 503/pricer-outage/stale-underlying drill asserting bounded terminal request fanout, REST/last-good fallback and recovery; assert no silent data loss, bounded logs and clean alerts.

**#63 — BFF and market-data interface parity (P1/P2/P3)**
The 2026-12-16 read-only maker/trader interface review opened #63a–#63n. #63a–#63m (durable
clientOrderId, ACK/RESULT/FULL lifecycle, scoped mass-cancel, options query/history scoping,
fill-level history, unified private streams, canonical metadata/status/error/rate-limit contracts,
market-data REST parity, extensions and conformance matrix) are complete in History. The
remaining optional/deferred slice is:

- **#63n (P3; open, partial; 2026-12-17 enhancement slice landed)** — BFF and market-data enhancement suite: optional WebSocket trading API, OCO/order lists, MMP, portfolio/SPAN margin views (coordinate #46a D19), wider kline intervals, all-market streams and richer liquidation/ADL/options risk analytics; full Binance SDK auth/signing remains postponed under #37g/#1b. Landed slice: market-data `!miniTicker@arr`/`!ticker@arr` periodic sorted arrays over all live non-synthetic symbols with subscribe snapshot and `--all-market-interval-ms` (default 1000 ms, 0 disables), `/info` advertises configured `bar_intervals_ms` so wider `kline_<interval>` streams work when enabled on both engine/service, BFF read-only `/fapi/v1/positionRisk` exposes isolated position size/entry/mark/uPnL/liquidation/margin plus additive `maintenanceMargin`/`equity`/`health`/`adlRank`, and #64c (History) added the additive batched `optionMarkPrice@batch` stream plus e-less `bookTicker` recognition. Remaining slices stay optional/deferred: WebSocket trading API, OCO/order lists, MMP, portfolio/SPAN margin (D19), richer options risk analytics and full Binance auth/signing, plus 2026-12-17 report protocol backlog: deeper depth defaults, ETag/304 adoption for discovery/chain polling and options-mark history analytics.

**#60 — trading-terminal trader review follow-ups (P3 remainder)**
The 2026-12-15 trader QA review (`TERM-001`–`TERM-305`) is complete except the enhancement suite
below (#60a–#60r landed in History). The 2026-12-17 report backlogs are folded into #60s and the
#64 pieces.

- **#60s (P3; open, partial)** — review roadmap Phase 3 enhancements plus the 2026-12-17 report backlogs: charting suite (indicators/MA/EMA/BOLL/VWAP, drawings, fullscreen, crosshair, more intervals, mark/index overlay), depth/heatmap and deeper book levels (20+)/grouping presets/visible depth scale/show-more/cumulative labels/sticky mobile ladder, trade analytics and compare, one-click trading/keyboard submit and remembered preference, order-type parity (STP selector, trailing stop, peg, market-to-limit, spot OCO/bracket, perp last-price triggers/STOP_MARKET/TAKE_PROFIT_MARKET, GTD presets; align ticket support with advertised exchangeInfo types), position management (partial/limit close, inline TP/SL edit, per-position margin add/remove, realized PnL column, leverage/margin-mode editing, reduce-only prefill; options partial close/manual exercise when supported), options combo/strategy batch-leg execution, chain-row amend/cancel hover actions, watchlist/favorite strikes, cross-expiry all view, Greeks toggle, payoff/exercise/close-at-expiry hints, recent trades/book-depth aggregation, direct contract search, richer history filters/export, expiry countdown/auto-switch/settled history, wallet valuation/hide-zero/copy IDs/export-import/direct perp↔options route progress/optional deposits-withdrawals, notification per-user/target buckets, browser notification/webhook, MM alert grouping/mute/fill-size threshold/sound coalescing, session/build-reload persistence and Reload notice, chart accessibility alternatives, MM bulk cancel/select/flatten, quote controls (post-only default, bps offset, mass amend, pause quoting) and risk dashboard (net Greeks by expiry/underlying, aggregate margin/free collateral, stress loss), mobile bottom dock/card rows/calls-puts toggle/landscape; fee-tier preview and localization. The analysis-only strategy builder and IV smile/wireframe (UI-4) are complete in History.
[`reports/`](./reports) has the 2026-12-17 findings.

**#43 — ledger scale and storage (P1; design complete, implementation deferred)**
Shared spot/perp design: [`docs/LEDGER_SCALE_DESIGN.md`](./docs/LEDGER_SCALE_DESIGN.md). The
implementation is deferred (see the Deferred section).

- **#43c (deferred — P3 implementation)** — RocksDB/LSM `LedgerStore` under OpenRaft, checkpoint snapshots and crash/replay benchmark. Design decision recorded; implementation and 10M-row evidence deferred.
- **#43e (deferred — P3 implementation)** — Product-scoped user-range cells, sequence→cell router, clearing-account postings and shadow-cell migration. Design decision recorded; two-cell/cutover drill deferred.

**#38 — PostgreSQL projection and reconciliation (P1)**

- **#38a (P1; open)** — Schema/migrations plus projector batch and checkpoint. Done when committed ledger batches project exactly once.
- **#38b (P1; open)** — Rebuild from journal plus outbox/idempotency. Done when a full rebuild reproduces the ledger view.
- **#38c (P1; open)** — Projector lag/backpressure/health metrics and alerts. Done when lag is visible and a stalled projector alerts.
- **#38d (P1; open)** — Engine open-order/hold and custody reconciliation. Done when a seeded mismatch is reported.
- **#38e (P1; open)** — Backup/restore drill for the projection database. Done when a restore matches the ledger checkpoint.

**#40 — ledger authorization and withdrawals (P1; user withdrawals postponed)**

- **#40a (P1; open)** — Scoped mTLS/auth and permission bits for submit/settle/read/admin. Done when every ledger API rejects an unpermitted caller. This is service-to-service authorization, not user management.
- **#40b (postponed — P3 until user management)** — Withdrawal holds, approvals and allowlists. Done when an approved withdrawal debits once and a denied one leaves balances unchanged. Revisit with #1b/#37g.
- **#40c (P1; open)** — Dual-control adjustments and hash-chained audit. Done when the chain verifies and a single-actor adjustment is refused.

**#37 — order-system/clearing hardening (P1; #37g postponed)**

- **#37g (postponed — P3 until user management)** — Signed exchange API: add `X-MBX-APIKEY` identity, HMAC-SHA256 `signature`, `recvWindow` and per-key permissions to the borrowed `/api/v3/*` routes. Done when a signed request is accepted and a bad signature is rejected. Revisit with #1b/#40b.

**#39 — ledger Raft/Kubernetes hardening (P1)**

- **#39c (P1; blocked on #38)** — Database-failover drill. Done when a projector DB failover preserves the checkpoint.

**#13 — Profile A feed hardening (P1)**

- **#13a (P1; open)** — Aeron image-registration race. Done when concurrent registration is deterministic in the lab.
- **#13b (P2; open)** — Single-node multi-subscriber behavior. Done when two subscribers on one node receive identical frames.

**#18 — capacity and soak assurance (P2)**

- **#18c (P2; open)** — Real NATS/Aeron ingestion under load. Done when both transports pass the same fan-out shape.
- **#18d (postponed — P3 until user management)** — Multi-host, TLS/auth capacity run. Done when one run covers multiple hosts with authentication enabled. Revisit after #1b/#40b.

**#41 — ledger performance (P2)**

- **#41c (P2; open)** — Zero-copy codec, buffer pool and dedicated runtime. Done when measured against the current baseline.

**#7 — supply-chain and namespace hardening (P1)**
#7a is complete (History: SHA-pinned actions, digest-pinned base images, `check-pins.py`, RustSec
`cargo audit` and SPDX SBOM workflow).

- **#7b (P1; open)** — Restricted/default-deny namespaces and TDengine policy. Done when an unlisted namespace cannot reach the services.
- **#7c (P1; open)** — Namespace-scoped bridge/backup RBAC. Done when bridge/backup tokens cannot read unrelated namespaces.

**#20 — incompatible-upgrade drill (P1)**

- **#20a (P1; open)** — Automation for backup/drain/stop/apply/restart/verify/re-enable. Done when one command runs the sequence.
- **#20b (P1; open)** — Ledger change-window dry run. Done when the ledger cell survives the automated drill.
- **#20c (P1; open)** — Engine change-window dry run. Done when one shard survives the automated drill.

### First OrbStack passes

#1a/#1c/#1d/#1e are the remaining P0 internal-security production gates, partly reproducible in
the lab. User-facing authentication (#1b), the signed API (#37g) and withdrawals (#40b) are
postponed with user management. The ranked queue above is authoritative; these passes summarize
the production-gate sequence.

1. **Platform security/rollout + feed correctness** — #20a automated incompatible-upgrade drill,
   #7b/#7c namespace/RBAC/default-deny and #13a feed race; #1a/#1c/#1d/#1e remain P0 production
   gates that cannot be fully verified on one host.
2. **Projection, service auth and multi-node NATS** — #38a PostgreSQL schema/projector, #40a ledger
   service auth, then #38b–#38e and #40c; #39c follows #38. #8 multi-node NATS is complete
   (History).
3. **Options close-out and performance** — remaining options evidence is the #57 1M-position/
   snapshot acceptance rerun; implementation is complete.
4. **Feed evidence** — #33 Aeron publication lifecycle.
5. **Capacity/performance/product depth** — #18c feed ingestion load, #41c codec/runtime, #13b
   multi-subscriber, #15/#17/#24–#26/#31 evidence and #64g–#64l terminal/perp depth.
6. **Production-gate track** — #1a/#1c/#1d/#1e (P0), #9/#10 multi-host storage/fabric evidence
   (P1), #12 gateway decision (P2 deferred; P1 when triggered), and the postponed user-auth items.

The `P0`–`P5` phases inside the historical-bar design are implementation phases, not this file's
P0 defect priority; the historical-bar work (#17 active; #2/#3/#16 done in History) is P2 here.

## Caveats and deferral decisions

- **Options priority:** options remains the top product track; the ledger, discovery, pricer,
  BFF/REST, workers, control plane, terminal and worker supervisors are live. The #57 1M-position
  acceptance rerun is the remaining options evidence; #58 is complete. Do not start the deferred
  ledger scale (#43c/#43e), user management or optional perp-depth work ahead of unblocked P0/P1
  items.
- **Live-terminal reports (#64; 2026-12-17):** the three reports under `reports/` are consolidated
  into #64a–#64o. #64c (options chain/WS resilience), #64d (rotated/expired lifecycle/settlement),
  #64e (options order/exercise history pagination/labels) and #64f (notification scoping/dedupe/
  copy), plus the #63d/#63e/#63h/#63k backend endpoints and the `defaultOptionExpiry` fix, are
  complete in History. Open residuals are #64a/#64b and #64g–#64o; #62e (History) covers the
  pricer/index-feed outage, with observability/fault-injection facets in #62g/#62h. `liquidity-rs`
  simulator user-ID changes are external (#64o); report environment pod rolls/503s are not
  reproducible product defects.
- **Gateway (#12):** no public gateway is built until a secured public edge (service TLS and,
  when user management exists, user authentication), packaging, a second non-Rust client or
  automated cutover requires it. The design stays in `docs/GATEWAY_ROUTING.md`; user auth is
  postponed.
- **Aeron Raft transport (#30):** not adopted; the gRPC/tonic transport is the only Raft
  transport. `docs/TRANSPORTS.md` is historical.
- **Local-lease semantics (#26, Raft matrix):** idempotency keys cover retries;
  `Place.client_order_id` and `Cancel`/`Amend.client_request_id` share one dedupe namespace, and a
  follower write returns a typed 503 with the leader address. Unkeyed mutations must not be
  blind-retried. `POST /events` consumers resume from `(log_index, ordinal)` and dedupe on
  `event_id`.
- **Control-plane truth (#1, #9, #28):** desired state stays in CRDs through the API server; never
  connect to etcd directly and never put WAL/snapshot/order-book/events/market data in etcd. Use
  Postgres/object storage only for audit, a query/read model or long-term history.
- **Observability (#15):** the lab stack is intentionally off to save memory requests; restore it
  before starting observability work or relying on alerts/dashboards.
- **Market-data plan (#22, #23, #33, #34, #18):** the reference path is live. U9's depth
  contiguity and sparse first-fill bars are in History; multi-instance parity and the `/metrics`
  runbook are complete (#23, History); Aeron publication lifecycle is #33; bar `q`/wire v8 is
  deferred in #34 because the service derives kline `q` itself; the Linux pinned fan-out run left
  open by U15 is in #18. The feed still has no bar timer, so a quiet market publishes no kline
  until a fill.
- **History writer rollout (#3; P2 residual):** the writable history services run a single
  `Recreate` replica with an HPA capped at one and a bound 1 Gi `ReadWriteOnce` spool PVC; the
  fence/replay evidence is in History. Remaining: PVC quota/eviction behavior and a true
  two-writer split-brain drill.
- **Market-data audit residuals (2026-11-30 audit, condensed):** the audit is archived in
  `docs/MARKET_DATA_SYSTEM_AUDIT_2026-11-30.md`; all blockers and substantive correctness findings
  are remediated. Remaining open residuals are MDS-I09 (market-data Origin/Host/per-IP policy and
  route allowlist; security gates `#1a/#1c`), MDS-I21 (TDengine Secret/TLS; `#1d`), MDS-I25 (NATS
  auth/mTLS; `#1d/#18c`), MDS-S01 (REST/TDengine redirect hardening; `#1c`), MDS-S03/S04 (archive
  durability/trade-ID bounds; `#31`) and the partial MDS-S05 detached transport-source task join.
  Evidence residuals are the live two-writer split-brain drill above, concurrent live gap/revision
  writes, archive importer/reconciler (`#17`) and multi-host transport/TLS (`#10/#18c/#1d`);
  MDS-I23 production CRs must set API CIDR/ports and MDS-SQL10 notices can expire if a writer is
  stopped longer than KEEP.
- **Ledger lab (#37):** the lab cell is `LedgerService/ledger-ha`; `ledger-ha.yaml` is the static
  bootstrap fallback and `ledger-ha-lab.yaml` adds OrbStack node/pod access. The ingestor
  initial-`EventsStatus` backoff and `spec.httpWrites` guard are live. `fx-eu-02` is Reserved, so
  the `audusd`/`usdjpy` targets return `503` until that shard starts.

## History

Completed work is recorded in [`docs/HISTORY.md`](./docs/HISTORY.md); `git log -- TODO.md`
preserves the full inline record from earlier revisions.
