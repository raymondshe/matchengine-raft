# TODO

Last reviewed: 2026-12-21. Working roadmap only; completed work lives in
[`docs/HISTORY.md`](./docs/HISTORY.md) and git history (`git log -- TODO.md`). Measurements remain
in [`docs/PERFORMANCE.md`](./docs/PERFORMANCE.md). See `AGENTS.md` for commands and the current
branch state.

## Current baseline

The engine runs OpenRaft 0.10.2 with a segmented WAL, snapshot v11 and wire v7, exact 18-scale
`Fixed` values, the v11 order-type set with STP and asset-aware fees, a replicated event log,
local-lease reads, bounded admission and Aeron/NATS market-data egress. One process or cluster
trades one symbol; multi-symbol isolation is deployment-level.

The spot ledger, perp ledger and options ledger are separate OpenRaft services:
`ledger/` (wire 7, snapshot 9), `perp_ledger/` (wire 8, snapshot 9) and `options_ledger/`
(own wire/snapshot release train). The spot and perp ledgers implement order intents, replicated
outbox leases, ordered engine-event application, settlement and the spot escrow bridge.
Perpetual V1 is live (isolated-margin positions, mark/funding, liquidation/ADL/backstop,
conditionals/routing, workers and the BFF/terminal surface). Options V1 is live: the options
ledger, dynamic market-data discovery, off-ledger pricer/risk service, BFF/Binance-compatible
REST surface, expiry/risk workers, control plane, supervisor family shard, worker supervisors and
the chain-first terminal. The #53 `LiveContract` read model is live; only the optional direct-etcd
#53e remains deferred. Options-ledger scale and acceptance evidence is in
[`docs/options/OPTIONS_LEDGER_ACCEPTANCE.md`](./docs/options/OPTIONS_LEDGER_ACCEPTANCE.md).

The cloud-native Kubernetes control plane (`k8s_control_plane/`) manages the `matching.io/v1`
CRDs through the API server with a Lease-elected operator, one-pod-at-a-time rolls,
release/capacity gates, scheduled signed backups and a manager GUI/API. The quickstart lab
(`match-quickstart`) runs the
146-contract options chain across four expiries plus two spot and two perp user-range ledger
shards, the options ledger, the shared order BFF, market-data service and terminal. The React terminal (`trading_terminal/`) is the shared
chain-first spot/perp/options desk; open live-terminal review follow-ups are #64m–#64o
below.

**Working order (2026-12-18).** The lab-ranked P0 queue is clear; the active queue is
led by the security/rollout/feed gates (#20a, #7b–#7c, #13a), the PostgreSQL
projection (#38a–#38e), ledger service auth (#40a/#40c/#39c), the remaining P2 product/evidence
queue (#33, #41c, #15, #17, #24–#26, #31, #13b, #18c, #46a), and the P3
polish/enhancement items. Keep the P0 internal-security gates and
blocked/multi-host evidence (#1a/#1c/#1d/#1e, #9/#10) in the production-gate track and postponed
user-auth items out of the queue.

The ledger scale storage implementation (#43c) and the remaining #43e migration/fencing pieces are deferred; the static two-shard spot/perp user-range slice landed on 2026-12-20. The direct-etcd billboard service (#53e) is deferred.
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
implementation note below.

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

**Decision (2026-12-09; amended 2026-12-20).** The shared spot/perp scale and storage design is
complete in [`docs/LEDGER_SCALE_DESIGN.md`](./docs/LEDGER_SCALE_DESIGN.md), and the #43d 1M-account
restart/soak is good enough for the current planning horizon. The static two-shard spot/perp
user-range slice (user-range guards, routers, cross-shard clearing postings, bridge/BFF routing and
the quickstart two-shard deployment) landed on 2026-12-20 per
[`docs/LEDGER_USER_SHARDING_DESIGN.md`](./docs/LEDGER_USER_SHARDING_DESIGN.md); the replicated
catalog, fencing, migration protocol, router journal/receipts and the RocksDB `LedgerStore` remain
deferred. Keep the design and sizing in `docs/` as the reference and do not start the remaining
storage/migration pieces ad hoc.

Deferred pieces:

- **#43c (deferred — P3 implementation)** — RocksDB/LSM `LedgerStore` under OpenRaft, snapshot
  checkpoints and crash/replay benchmark.
- **#43e (partial — static two-shard slice landed 2026-12-20; remaining P3 implementation
deferred)** — product-scoped user-range cells, sequence→cell router and cross-cell clearing
  postings are implemented for spot and perp in the quickstart lab; the replicated catalog,
  `ShardConfig`/`RouteStamp` fencing, posting receipts, router journal and shadow-cell migration
  drill remain deferred.
- The perp-facing user-range routing residual in #46g follows this deferral.

**Revisit trigger:** any of:
1. a cell reaches 80% of the published envelope (8M spot account rows/4M holds or the perp
   position/margin budget);
2. a storage/snapshot incident repeats at the current cell size;
3. a product go-live or multi-region requirement needs more than one cell;
4. the roadmap explicitly schedules the implementation phase.

## Ranked queue (authoritative)

**Priority review (2026-12-18).** The lab-ranked P0 queue is clear; the active queue is led by the
P1 security/rollout/feed/projection/auth gates and the blocked P1 evidence gates #9/#10. P2 covers
the platform/evidence queue; P3 covers terminal/console polish, enhancements,
deferred and optional work. Options remains the top product track, but no unblocked P2/P3 item
precedes an unblocked P1 item. The 2026-12-17 live terminal review findings are consolidated into
the open #64 items below.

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
| 1 | #20a | #20 | P1 | Ops | Automated incompatible-upgrade drill | open | yes | One command for backup/drain/stop/apply/restart/verify/re-enable. #45d's verified bundle/restore and the live #37d matrix are the primitives; #20b/#20c follow. |
| 2 | #13a | #13 | P1 | Feed/Correctness | Aeron image-registration race | open | yes | Concurrent Aeron image registration must be deterministic; the lab has the external-driver IPC/multicast harness. |
| 3 | #7b | #7 | P1 | Security | Restricted/default-deny namespaces and TDengine policy | open | yes | An unlisted namespace must not reach the services; finish the default-deny matrix and add the TDengine policy, paired with #7c. |
| 4 | #7c | #7 | P1 | Security | Namespace-scoped bridge/backup RBAC | open | yes | Bridge/backup tokens must not read unrelated namespaces; namespace-scoped RBAC plus a negative probe. |
| 5 | #38a | #38 | P1 | Scale/Projection | PostgreSQL schema and projector checkpoint | open | partial | Schema/migrations plus projector batch and checkpoint; committed ledger batches project exactly once. Full production verification remains a gate. |
| 6 | #40a | #40 | P1 | Security | Ledger service mTLS/auth and permission bits | open | partial | Service-to-service authorization for submit/settle/read/admin; every ledger API rejects an unpermitted caller. |
| 7 | #9 | — | P1 | Ops | Backup, registry and storage close-out | blocked here | no | Remaining: real object-storage cycle, real registry/digest pull and CSI snapshot drill. |
| 8 | #10 | — | P1 | Evidence | Multi-host fabric and bare-metal evidence | blocked here | no | Remaining: second host, Linux four-voter read/write and lease A/B, real clock drift, Aeron multicast, cgroup v2 isolation and pinned bare-metal workflow. |
| 9 | #33 | — | P2 | Functional | Aeron leadership-scoped publication lifecycle | open | yes | Close idle publications on leadership loss; embedded-driver test. Real multi-host fabric remains under #10. Source: `MARKET_DATA_PLAN` U10; 2026-12-01 plan review. |
| 10 | #31 | — | P2 | Func/Sec | Archive/replay durability and trade-ID bounds | open | yes | MDS-S03/S04. Object/PVC retention and checksums, replay through the assembler, archive fsync/rotation semantics and collision-free public trade IDs. |
| 11 | #25 | — | P2 | Functional | Ordered pre-trade rule pipeline | open | yes | Typed first-failure-wins halt/blacklist/notional/flow/cancel-ratio/STP policy outside the stateless desk and matching core. |
| 12 | #17 | — | P2 | Functional | Archive importer, reconciler and gap-gated reads | open | yes | `docs/HISTORICAL_BARS.md` P2: checksummed import, source reconciliation, audited revisions and `409` over known holes. |
| 13 | #62f | #62 | P2 | Ops | Worker reconnect and ledger-roll resilience | open | yes | Improve perp/spot worker and order-BFF leader/endpoint rediscovery and reconnect backoff during rolling updates (transient connection-refused warnings during the 22:51Z perp voter roll; the BFF gRPC channel hung after the ledger pod roll until the pod was restarted because a dead HTTP/2 connection was not detected); add keepalive/timeout reconnect and reduce warning noise; verify no dropped intents/settlements or stale terminal/BFF state across ledger/BFF/options-worker/pricer rolls (pricer degraded serving is #62e); investigate why the old perp voter entered backoff/startup failure before replacement. |
| 14 | #26 | — | P2 | Evidence | Raft acceptance evidence and scenario fidelity | open | yes | `docs/RAFT_EDGE_CASE_TEST_MATRIX.md` §6: isolated runs, `--test-threads=4`, ten-repeat P1 runs and recovery p50/p99. Decide whether E02 needs a live partition, E06 a real binary and E20 a process grid. |
| 15 | #62h | #62 | P2 | Evidence | Resilience fault-injection and recovery soak suite | open | yes | Scripted OrbStack drills for TDengine unavailable/memory pressure, stale or lost external quote feed, BFF health/probe load, ledger voter roll and ingestor restart; add the 2026-12-17 options chain 503/pricer-outage/stale-underlying drill asserting bounded terminal request fanout, REST/last-good fallback and recovery; assert no silent data loss, bounded logs and clean alerts. Overlaps #18a/#18b, #64c. |
| 16 | #62g | #62 | P2 | Observability | Resilience metrics, alerts and manager degradation truth | partial | yes | Remaining: alerts/panels for quarantine age, history lag/dropped events/bar gaps, BFF probe failures/restarts, pricer source errors/index-feed restarts/stale underlying-mark age and chain 503/fallback request rate, missing-mark warning throttling, worker reconnect failures and terminal data-health/degraded banner state; surface degraded components in manager health instead of green counts; restore the scaled-zero observability stack first. Overlaps #15/#61m/#64c. |
| 17 | #15 | — | P2 | Ops/Perf | Observability integration | open | yes | Remaining: Grafana panels/alerts and manager status for queue bytes, encode CPU, close/decode/source-loss/history counters; restore the scaled-zero `match-observability` stack first. |
| 18 | #24 | — | P2 | Performance | CRD scale and soak | open | yes | Thousands of symbols/CRs, status churn, API-server/etcd size, informer memory and workqueue latency. |
| 19 | #61j | #61 | P2 | Ops-Console | Error contract and scoped validation feedback (OPS-11) | partial | yes | Remaining: wrap Axum extractor/query/body/content-type rejections and 404/405 in the same JSON envelope, scope `create_empty_shard` validation to the candidate, and render expandable field-level issues in GUI. Review OPS-11. |
| 20 | #61k | #61 | P2 | Ops-Console | GUI live refresh and deep-link routing (OPS-12) | partial | yes | Remaining: include options in the live-refresh tick and show the quickstart order-desk front-door hint when no ingress is configured. Review OPS-12. |
| 21 | #61l | #61 | P2 | Ops-Console | GUI list scaling, grouping and data presentation (OPS-13) | open | yes | Server-side paging/filter/search/grouping (contracts by expiry, symbols by state/family), remove the bogus spot-ledger discovery line, surface chain/conditions and avoid whole-table rerenders; add global search palette. Review OPS-13. |
| 22 | #61m | #61 | P2 | Ops-Console | Health, operator lease/watch and validation observability (OPS-14) | open | yes | Readiness covering K8s API/CRD watch/operator lease/heartbeat/last reconcile/backup freshness, expose operator metrics service/links, clickable validation drawer and conditions/observedGeneration/log views. Review OPS-14. |
| 23 | #61n | #61 | P2 | Ops-Console | Manager API concurrency, idempotency and preconditions (OPS-15) | open | yes | Add Idempotency-Key + operation resources/SSE, resourceVersion preconditions, transactional/batched persistence and typed K8s 409/422 mapping; concurrent-operator tests. Review OPS-15. |
| 24 | #61o | #61 | P2 | Ops-Console | Lifecycle completeness for all resource families (OPS-10) | open | yes | Add schema-driven create/edit/scale/plan/delete forms (or guarded YAML/CR diff editor) and missing update/delete endpoints with validation and audit for every service family. Review OPS-10. |
| 25 | #13b | — | P2 | Feed/Evidence | Single-node multi-subscriber behavior | open | yes | Done when two subscribers on one node receive identical frames under load. Source: #13. |
| 26 | #41c | — | P2 | Performance | Ledger zero-copy codec, buffer pool and dedicated runtime | open | yes | Done when measured against the current baseline; bench first and keep the shared ledger-kit wire shape. |
| 27 | #18c | — | P2 | Feed/Evidence | Real NATS/Aeron ingestion under load | open | yes | Done when both transports pass the same fan-out shape. |
| 28 | #46a | #46 | P2 | Perp-Design | Perpetual design decision sign-off and capacity budget | open | yes | D1/D2/D4/D6/D8/D11/D18/D21 are decided/recorded; sign off remaining D3, D5, D7, D9, D10, D12–D17 and D19–D20 (one-way vs hedge, collateral, linear/inverse, funding, liquidation/insurance/ADL, leverage tiers, reduce-only, routing details, performance target, independent rollout, fees, chart of accounts, portfolio margin, compliance postponed, API scope), publish the capacity budget and version the v1 contract spec. See `docs/perp/PERPETUAL_DESIGN.md`. |
| 29 | #12 | — | P2 | Deferred | Gateway integration | deferred by decision | partial | `docs/GATEWAY_ROUTING.md`: activate only for a secured public edge, a second non-Rust client or automated cutover. Keep keyed retries and typed leader redirects; do not build A/F speculatively. P1 when the public-edge trigger fires. |
| 30 | #29 | — | P3 | Security | Lab-only hardening | open | yes | Root/iptables removal and ingress-nginx Secret scope; keep out of production overlays. |
| 31 | #27 | — | P3 | Performance | Deferred performance experiments | open | yes | F4b/F6/F7/F8 and A4/B3/B4. Bench first; do not repeat the reverted inline fill buffer, arena allocator, or losing bucket/sorted-vector prototypes without a new measured hypothesis. |
| 32 | #28 | — | P3 | Docs | GUI, automation, federation and operator runbooks | open | partial | Remaining order-system forms/actions, migration forms, filters/pagination/diffs/SSE, CLI/OpenAPI/admission surface, multi-cell projection and capacity/DR troubleshooting docs. |
| 33 | #30 | — | P3 | Optional | Engine optional work | open | partial | Remaining: wire negotiation, config exposure, benchmarks/callbacks, transport experiments, backpressure, async-WAL productionization, binary/ITCH/compressed payloads and genuinely required product extensions. |
| 34 | #60s | #60 | P3 | Trading-UI | Terminal enhancement suite: charting, analytics, order types, MM workflows and options combos | open | partial | Terminal review Phase 3 enhancements plus the 2026-12-17 report backlogs: indicators/drawings/alerts/multi-layout/compare, depth/heatmap and deeper book levels/grouping presets/show-more levels/cumulative Total-vs-Notional labels/sticky mobile ladder, trade analytics, one-click trading/keyboard submit, order-type parity (STP, trailing, peg, market-to-limit, spot OCO, last-price perp triggers/STOP_MARKET/TAKE_PROFIT_MARKET, GTD presets; align ticket support with advertised exchangeInfo types), position management (partial/limit close, inline TP/SL edit, per-position margin, realized PnL, leverage/margin-mode edit, reduce-only prefill; options partial close/manual exercise when supported), options strategy batch-leg execution/combos, chain-row amend/cancel hover actions, watchlist/favourite strikes, cross-expiry all view, Greeks toggle/normalization, payoff/exercise/close-at-expiry hints, recent trades/book-depth aggregation, direct contract search, richer history filters/export, expiry countdown/auto-switch/settled history, wallet valuation/hide-zero/copy IDs/export-import/direct perp↔options route progress/optional deposits-withdrawals, per-user/target notification buckets, browser notification/webhook, MM alert grouping/mute/fill-size thresholds/sound coalescing, session/build-update persistence, chart a11y alternatives, MM bulk cancel/select/flatten, quote controls (post-only default, bps offset, mass amend, pause quoting), risk dashboard (net Greeks by expiry, aggregate margin/free collateral/stress loss), mobile bottom dock/card rows/calls-puts toggle/landscape; fee-tier preview and localization. The 2026-12-17 report backlog is folded into this item. |
| 35 | #63n | #63 | P3 | Optional | BFF and market-data enhancement suite | open | partial | Remaining optional slices: WebSocket trading API, OCO/order lists, MMP, portfolio/SPAN margin views (coordinate #46a D19), richer options risk analytics and full Binance SDK auth/signing (postponed under #37g/#1b), plus 2026-12-17 report protocol backlog: deeper depth defaults, ETag/304 adoption for discovery/chain polling and options-mark history analytics. Source: interface review §5; live-terminal reports. |
| 36 | #64m | #64 | P3 | Trading-UI/A11y | Terminal keyboard/accessibility semantics (TMR-10, OPT2-08) | open | yes | Options chain clickable `<td>` price cells lack tab semantics, row shortcuts only target the call row and keyboard users cannot select puts or a specific bid/ask; workspace/bottom/orders/interval tablists lack `role=tab`/`aria-selected`; small 8.5–10 px text and 19–23 px mobile targets; charts/canvas lack keyboard summaries; ensure color is not the only buy/sell cue; focus restoration for mobile sheet/notification popover and aria-live fill/cancel announcements needed. Make cells focusable buttons/grid with arrow nav and put/call shortcuts, add tab semantics/focus mgmt, raise minimum text/target sizes, chart alternative summaries, and test with keyboard/screen reader. Source: TMR-10, OPT2-08, experience P2-6/enhancement 11. |
| 37 | #64n | #64 | P3 | Trading-UI/History | Spot/perp trade-history chronological ordering (TMR-09) | open | yes | `/api/v3/myTrades` returns order matches in descending trade-id order across mixed timestamps and the terminal renders as received; sort by time descending or return a time cursor on the BFF, with tests covering mixed timestamps. Source: TMR-09. |
| 38 | #61p | #61 | P3 | Ops-Console | Console proxy depth: /ready, metrics summary, pod selection, action-log shipping (OPS-16) | open | yes | Expose selected read-only `/ready`/metrics summaries through the proxy, ship persisted console action logs to an external sink, allow pod selection per process and tighten per-kind whitelists. Review OPS-16. |
| 39 | #61q | #61 | P3 | Ops-Console | Control-plane accessibility, focus and dialog semantics (OPS-17) | open | yes | Role=dialog/aria-modal/focus trap+restore for modals, fix nav aria semantics, add reduced-motion support, wrap tables and improve small-screen behavior. Review OPS-17. |
| 40 | #61r | #61 | P3 | Ops-Console | Operator workflow enhancements (OPS-18) | open | yes | Cell overview/health wall, global search/filter, bulk guarded actions with per-item results, change history/rollback, config diff, secret-reference preflight and SSE live updates. Review OPS-18. |
| 41 | #64o | #64 | P3 | Ops/Demo | Quickstart demo simulator user-ID isolation and clean-demo-user documentation (P1-3) | open | yes | External `liquidity-rs` simulators use user 1/2/3 and `recover_stale_orders` cancels open orders for `SIM_USER_ID`, so default demo user 1 sees bot orders cancelled/amended and flooded notifications; move simulators to dedicated IDs (e.g. 9001–9003), scope stale-order recovery to bot client ids, reserve 1–4 for traders and document a clean demo user. External repo change plus quickstart seed/docs note. Source: experience P1-3. |
| 42 | #34 | — | P3 | Deferred | Bar quote volume and wire v8 (U9 residual) | deferred by decision | yes | `BarRecord` has no `quote_volume`; the service derives kline `q` from trades. The wire is already v7, so adding `q` is a v8 break requiring a coordinated engine/service rollout. Revisit when a native consumer needs `q` or at the next wire break. Source: `MARKET_DATA_PLAN` U9; 2026-12-01 plan review. |
| 43 | #32 | — | P3 | Optional | Optional Aeron profiles | blocked on benchmark | no | Only if NATS misses the latency target and multi-node CNI/VPC tests pass. |

The table is **0 P0 (lab-ranked), 8 P1 (6 active/partial, 2 blocked here), 21 P2 (20
active/partial, 1 deferred by decision) and 14 P3** items. #61j/#61k and #62g are partial and
their notes list only the remaining work. Ranked rows point at the Round-sized work breakdown below for active
pieces and the open #64 items.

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
conditions exist. #8's three-pod NATS cluster removes the lab SPOF; service identity/mTLS
follows #1a. #38a/#40a are P1 and ranked in the active queue because a meaningful subset is
reproducible. User-facing auth (#1b), signed API (#37g), withdrawals (#40b)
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
Remaining #46 work: the design gate #46a, remaining user-range routing pieces (graded close-only,
router journal/migration; the static two-shard slice landed with #43e), D19 portfolio margin (P3)
and compliance/KYC residuals (postponed with user management). #46c's external-oracle
evidence remains lab-limited.

- **#46a (P2; open, design; D1, D2, D4, D6, D8, D11, D18 and D21 decided/recorded)** — D1 is settled: separate perp ledger + bridge. D2 is settled: isolated margin v1; cross/portfolio margin is a later phase tracked with D19. D4, D6 and D8 are recorded at MVP scope (mark, funding, liquidation/insurance/ADL). D11 is settled: user-range sharding aligned with the spot/order-system shards, engine per symbol. D21 is settled: one cell v1 with the sequence→cell router and cross-cell postings for sharding. D18 is settled: an idempotent bridge worker with a durable transfer table in the perp ledger and the existing spot `Deposit`/`Withdraw` primitives. Sign off the remaining [`PERPETUAL_DESIGN.md`](./docs/perp/PERPETUAL_DESIGN.md) decisions D3–D10, D12–D17 and D19–D20: one-way vs hedge, collateral, linear/inverse, oracle/mark and mark transport/WAL budget (D20), funding, liquidation/insurance/ADL, leverage tiers, reduce-only, perp shard routing details, performance target, independent wire/snapshot rollout, fees, chart of accounts, cross-product margin, compliance (postponed with user management) and API scope. The scale audit for thousands of symbols and ~1M positions is [`docs/perp/PERPETUAL_SCALE_AUDIT.md`](./docs/perp/PERPETUAL_SCALE_AUDIT.md); the competitive review is [`docs/perp/PERPETUAL_INDUSTRY_NOTES.md`](./docs/perp/PERPETUAL_INDUSTRY_NOTES.md), and its practices (three-reference mark, price bands, grouped insurance, incremental liquidation, portfolio-margin gap) are folded into the design. Done when the decisions are recorded, the capacity budget is published, and the v1 contract spec is versioned.

- **Later margin phases (P3; deferred)** — D2 is isolated v1. Cross margin and portfolio margin
  (D19) are deliberately deferred; revisit after the isolated perp market, bridge and liquidation
  path are proven. Do not add cross-margin fields to the v1 wire/snapshot. See
  [`docs/perp/LIQUIDATION_AND_FUNDING.md`](./docs/perp/LIQUIDATION_AND_FUNDING.md).
- **#46g (deferred/postponed pieces only)** — portfolio margin (D19), remaining user-range routing
  pieces (D11, static two-shard slice landed; fencing/migration deferred with #43e) and compliance
  remain deferred/postponed.

**Options V1**
Optional deferred alternatives remain #53e (direct-etcd billboard) and multi-book engine grouping.
Current contracts live in [`docs/options/README.md`](./docs/options/README.md).

**#65 — options expiry and settlement forecast (planning slate; P2/P3)**
The expiry/settlement outlook in the READMEs is tracked here as a directional forecast, not a
release commitment and not part of the ranked queue until scheduled. The V1 baseline is live:
single-leg European cash settlement, daily expiry rotation, cutoff/close-only → expiry halt and
order cancellation, source-quorum settlement price with evidence, ITM auto-exercise, zero-sum cash
postings, fees, insurance/shortfall waterfall, immutable settlement record and tombstone/retention
cleanup.

- **#65a (P2; forecast)** — Settlement-index transparency, source-quorum observability and
  dispute/recovery drills: publish the settlement sources/window/quorum/fallback rule, expose
  stale or divergent sources in metrics/alerts, add missing-source, delayed-settlement and
  price-dispute runbook drills, and keep the no-invented-price guarantee explicit.
- **#65b (P2; forecast)** — Expiry/settlement analytics, notifications and terminal previews:
  expiry calendar and countdown/auto-switch, expected intrinsic/settlement preview, settlement
  record and exercise-history export, user notifications and manager visibility; coordinate with
  #60s and #63n.
- **#65c (P2; forecast)** — Cash-secured put policy and near-expiry stress: land the O8
  cash-secured put policy slice, near-expiry margin/stress scenarios and auto-exercise/assignment
  previews with ledger tests.
- **#65d (P2; forecast)** — Large-chain expiry/settlement soak and options-ledger user-range
  sharding: exercise expiry/settlement workers and rotation across many contracts and expiries,
  and align options user-range cells with the #43e design only when scheduled.
- **#65e (P3; forecast)** — Multi-leg/combo exercise and settlement netting with RFQ/block/combo
  execution: define combo/RFQ netting and settlement rules and build on a later combo service,
  not the single-leg matcher.
- **#65f (P3; forecast)** — American exercise and physical delivery if product demand requires;
  keep European cash-settled V1 unchanged until then.
- **#65g (P3; forecast)** — Options on futures/perpetuals, multi-underlying chains,
  portfolio/SPAN cross-product margin (coordinate #46 D19) and on-chain mechanics.

**#64 — live terminal trader/market-maker review follow-ups (P2/P3; 2026-12-17 reviews)**
Open review follow-ups are #64m–#64o below. Environment noise (pod rolls/503 bursts, test-account
limits, simulator IDs) is out of scope except #64o; the multi-leg strategy workspace is
analysis-only by design (enhancement #60s).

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
Open operator-review pieces: #61a is the production authentication gate; #61j–#61r are
lab-verifiable follow-ups.

- **#61a (P0; open, overlaps #1a/#1c/#1d/#1e; production gate not lab-ranked)** — OPS-01: OIDC+PKCE/RBAC/TLS, session+CSRF, internal-only listener and authenticated actor attribution for manager and console actions.
- **#61j (P2; partial)** — OPS-11: remaining are JSON envelopes for Axum extractor/query/body/405 paths, scoped candidate validation and GUI field-level feedback.
- **#61k (P2; partial)** — OPS-12: remaining are the options live-refresh branch and an order-desk quickstart front-door hint.
- **#61l (P2; open)** — OPS-13: paged/filterable/grouped lists, remove bogus spot-ledger discovery line, surface chain/conditions and add global search.
- **#61m (P2; open)** — OPS-14: health/readiness covering K8s API/watch/operator lease/heartbeat/reconcile/backup freshness; metrics links; validation drawer and conditions/log views.
- **#61n (P2; open)** — OPS-15: Idempotency-Key/operation resources/SSE, resourceVersion preconditions, transactional CRD persistence and typed conflict errors.
- **#61o (P2; open)** — OPS-10: schema-driven create/edit/scale/plan/delete forms or guarded YAML editor plus missing update/delete endpoints for all resource families.
- **#61p (P3; open)** — OPS-16: proxy `/ready`/metrics summaries, pod selection, shipping persisted console action logs to an external sink and tightening per-kind whitelists.
- **#61q (P3; open)** — OPS-17: dialog role/aria-modal/focus trap, nav aria semantics, reduced motion, table wrappers and responsive polish.
- **#61r (P3; open)** — OPS-18: cell health wall, global search/filter, bulk guarded actions, change history/rollback, config diff, secret preflight and SSE updates.

**#62 — runtime resilience and degradation follow-ups (P2; OrbStack health sweep 2026-12-15)**
Open/partial residuals from the 2026-12-15 `match-quickstart` health sweep:

- **#62f (P2; open)** — Worker reconnect and ledger-roll resilience: improve perp/spot worker and order-BFF leader/endpoint rediscovery and reconnect backoff during rolling updates (transient connection-refused warnings during the 22:51Z perp voter roll; the BFF gRPC channel hung after the ledger pod roll until the pod was restarted because a dead HTTP/2 connection was not detected); add keepalive/timeout reconnect and reduce warning noise; verify no dropped intents/settlements or stale terminal/BFF state across ledger/BFF/options-worker/pricer rolls (pricer degraded serving is #62e); investigate why the old perp voter entered backoff/startup failure before replacement.
- **#62g (P2; partial, overlaps #15/#61m/#64c)** — Resilience metrics, alerts and manager degradation truth: remaining are alerts/panels for quarantine age, history lag/dropped events/bar gaps, BFF probe failures/restarts, pricer source errors/index-feed restarts/stale underlying-mark age and chain 503/fallback request rate, missing-mark warning throttling, worker reconnect failures and terminal data-health/degraded banner state, manager health degradation truth, and restoring the scaled-zero observability stack.
- **#62h (P2; open, overlaps #18a/#18b, #64c)** — Resilience fault-injection and recovery soak suite: scripted OrbStack drills for TDengine unavailable/memory pressure, stale or lost external quote feed, BFF health/probe load, ledger voter roll and ingestor restart; add the 2026-12-17 options chain 503/pricer-outage/stale-underlying drill asserting bounded terminal request fanout, REST/last-good fallback and recovery; assert no silent data loss, bounded logs and clean alerts.

**#63 — BFF and market-data interface parity (P3)**
Remaining optional/deferred slice:

- **#63n (P3; open, partial)** — BFF and market-data enhancement suite: remaining optional slices are WebSocket trading API, OCO/order lists, MMP, portfolio/SPAN margin views (coordinate #46a D19), richer liquidation/ADL/options risk analytics, and full Binance SDK auth/signing (postponed under #37g/#1b), plus 2026-12-17 report protocol backlog: deeper depth defaults, ETag/304 adoption for discovery/chain polling and options-mark history analytics. Source: interface review §5; live-terminal reports.

**#60 — trading-terminal trader review follow-ups (P3 remainder)**
Remaining trader-review work is the enhancement suite below; the 2026-12-17 report backlogs are
folded into #60s and the #64 pieces.

- **#60s (P3; open, partial)** — review roadmap Phase 3 enhancements plus the 2026-12-17 report backlogs: charting suite (indicators/MA/EMA/BOLL/VWAP, drawings, fullscreen, crosshair, more intervals, mark/index overlay), depth/heatmap and deeper book levels (20+)/grouping presets/visible depth scale/show-more/cumulative labels/sticky mobile ladder, trade analytics and compare, one-click trading/keyboard submit and remembered preference, order-type parity (STP selector, trailing stop, peg, market-to-limit, spot OCO/bracket, perp last-price triggers/STOP_MARKET/TAKE_PROFIT_MARKET, GTD presets; align ticket support with advertised exchangeInfo types), position management (partial/limit close, inline TP/SL edit, per-position margin add/remove, realized PnL column, leverage/margin-mode editing, reduce-only prefill; options partial close/manual exercise when supported), options combo/strategy batch-leg execution, chain-row amend/cancel hover actions, watchlist/favorite strikes, cross-expiry all view, Greeks toggle, payoff/exercise/close-at-expiry hints, recent trades/book-depth aggregation, direct contract search, richer history filters/export, expiry countdown/auto-switch/settled history, wallet valuation/hide-zero/copy IDs/export-import/direct perp↔options route progress/optional deposits-withdrawals, notification per-user/target buckets, browser notification/webhook, MM alert grouping/mute/fill-size threshold/sound coalescing, session/build-reload persistence and Reload notice, chart accessibility alternatives, MM bulk cancel/select/flatten, quote controls (post-only default, bps offset, mass amend, pause quoting) and risk dashboard (net Greeks by expiry/underlying, aggregate margin/free collateral, stress loss), mobile bottom dock/card rows/calls-puts toggle/landscape; fee-tier preview and localization.
The 2026-12-17 report backlog is consolidated into this item.

**#43 — ledger scale and storage (P1; design complete; static two-shard slice landed, storage/migration deferred)**
Shared spot/perp design: [`docs/LEDGER_SCALE_DESIGN.md`](./docs/LEDGER_SCALE_DESIGN.md). The
static two-shard spot/perp user-range slice landed on 2026-12-20
([`docs/LEDGER_USER_SHARDING_DESIGN.md`](./docs/LEDGER_USER_SHARDING_DESIGN.md)); the storage and
migration implementation remains deferred (see the Deferred section).

- **#43c (deferred — P3 implementation)** — RocksDB/LSM `LedgerStore` under OpenRaft, checkpoint snapshots and crash/replay benchmark. Design decision recorded; implementation and 10M-row evidence deferred.
- **#43e (partial — static two-shard slice landed 2026-12-20; remaining P3 implementation deferred)** — Product-scoped user-range cells, sequence→cell router and clearing-account postings landed for spot/perp (quickstart runs two shards each). Replicated catalog, fencing, posting receipts, router journal and shadow-cell/cutover migration drill remain deferred.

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
   service auth, then #38b–#38e and #40c; #39c follows #38. #8 multi-node NATS is running.
3. **Feed evidence** — #33 Aeron publication lifecycle.
4. **Capacity/performance/product depth** — #18c feed ingestion load, #41c codec/runtime, #13b
   multi-subscriber, #15/#17/#24–#26/#31 evidence and terminal/perp depth.
5. **Production-gate track** — #1a/#1c/#1d/#1e (P0), #9/#10 multi-host storage/fabric evidence
   (P1), #12 gateway decision (P2 deferred; P1 when triggered), and the postponed user-auth items.

The `P0`–`P5` phases inside the historical-bar design are implementation phases, not this file's
P0 defect priority; #17 is the open P2 historical-bar item here.

## Caveats and deferral decisions

- **Options priority:** options remains the top product track; the ledger, discovery, pricer,
  BFF/REST, workers, control plane, terminal and worker supervisors are live. Options-ledger
  acceptance evidence is in `docs/options/OPTIONS_LEDGER_ACCEPTANCE.md`. The expiry/settlement
  forecast (#65) is a planning slate and does not preempt ranked P0/P1 work. Do not start the
  deferred ledger scale storage/migration (#43c/#43e remaining), user management or optional
  perp-depth work ahead of unblocked P0/P1 items.
- **Live-terminal reviews (#64; 2026-12-17):** open residuals from the three 2026-12-17 live
  terminal reviews are #64m–#64o; #62e covers the pricer/index-feed outage, with
  observability/fault-injection facets in #62g/#62h. `liquidity-rs` simulator user-ID changes are
  external (#64o); report environment pod rolls/503s are not reproducible product defects.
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
- **Market-data plan (#33, #34, #18):** the reference path is live. Aeron publication lifecycle
  is #33; bar `q`/wire v8 is deferred in #34 because the service derives kline `q` itself; the
  Linux pinned fan-out run left open by U15 is in #18. The feed still has no bar timer, so a quiet
  market publishes no kline until a fill.
- **History writer rollout (#3; P2 residual):** the writable history services run a single
  `Recreate` replica with an HPA capped at one and a bound 1 Gi `ReadWriteOnce` spool PVC.
  Remaining: PVC quota/eviction behavior and a true two-writer split-brain drill.
- **Market-data audit residuals (2026-11-30 audit, condensed):** the audit is archived in
  `docs/MARKET_DATA_SYSTEM_AUDIT_2026-11-30.md`. Remaining open residuals are MDS-I09 (market-data
  Origin/Host/per-IP policy and route allowlist; security gates `#1a/#1c`), MDS-I21 (TDengine
  Secret/TLS; `#1d`), MDS-I25 (NATS auth/mTLS; `#1d/#18c`), MDS-S01 (REST/TDengine redirect
  hardening; `#1c`), MDS-S03/S04 (archive durability/trade-ID bounds; `#31`) and the partial
  MDS-S05 detached transport-source task join.
  Evidence residuals are the live two-writer split-brain drill above, concurrent live gap/revision
  writes, archive importer/reconciler (`#17`) and multi-host transport/TLS (`#10/#18c/#1d`);
  MDS-I23 production CRs must set API CIDR/ports and MDS-SQL10 notices can expire if a writer is
  stopped longer than KEEP.
- **Ledger lab (#37):** the lab cell is `LedgerService/ledger-ha`; `ledger-ha.yaml` is the static
  bootstrap fallback and `ledger-ha-lab.yaml` adds OrbStack node/pod access. The ingestor
  initial-`EventsStatus` backoff and `spec.httpWrites` guard are live. `fx-eu-02` is Reserved, so
  the `audusd`/`usdjpy` targets return `503` until that shard starts.
