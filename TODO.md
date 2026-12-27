# TODO

Last reviewed: 2026-12-27. Working roadmap only; completed work lives in
[`docs/HISTORY.md`](./docs/HISTORY.md) and git history (`git log -- TODO.md`). Measurements remain
in [`docs/PERFORMANCE.md`](./docs/PERFORMANCE.md). See `AGENTS.md` for commands and the current
branch state.

## Current baseline

The engine runs OpenRaft 0.10.2 with a segmented WAL, snapshot v11 and wire v7, exact 18-scale
`Fixed` values, the v11 order-type set with STP and asset-aware fees, a replicated event log,
local-lease reads, bounded admission and Aeron/NATS market-data egress. One process or cluster
trades one symbol; multi-symbol isolation is deployment-level. The quickstart engine shards keep
every-append fsync (`RAFT_WAL_FSYNC_MS=0`) and opt into async WAL (`raft.asyncWal: true`,
`MATCHENGINE_ASYNC_WAL=1`) with `raft.coreWorkers: 2` (`RAFT_CORE_WORKERS=2`).

The spot, perpetual, options and delivery-futures ledgers are separate OpenRaft services:
`ledger/` (wire 7, snapshot 9), `perp_ledger/` (wire 8, snapshot 9), `options_ledger/`
(wire 3, snapshot 5) and `delivery_ledger/` (wire 1, snapshot 1, `MRDLVSNAP`). The spot and perp
ledgers implement order intents, replicated outbox leases, ordered engine-event application,
settlement and the spot escrow bridge.
The ledger gRPC APIs use zero-copy `Bytes` envelopes with a sharded bounded buffer pool,
identical postcard wire versions, and an opt-in `RAFT_CORE_WORKERS` dedicated Raft runtime across
all four ledger binaries (#41c).
Perpetual V1 is live (isolated-margin positions, mark/funding, liquidation/ADL/backstop,
conditionals/routing, workers and the BFF/terminal surface). Options V1 is live: the options
ledger, dynamic market-data discovery, off-ledger pricer/risk service, BFF/Binance-compatible
REST surface, expiry/risk workers, control plane, supervisor family shard, worker supervisors and
the chain-first terminal. Delivery futures V1 is live in the OrbStack lab: `delivery_ledger/`
with inverse/base-coin margin and paged settlement plus dispatcher/ingestor/bridge/mark/expiry/
liquidator/supervisor workers, BFF `Product::Delivery` and native `/delivery/v1` reads, the
terminal Delivery workspace, `DeliveryLedgerService` control-plane cells and per-cell worker
supervisors, and BTC/ETH current + next quarter quickstart contracts. The operator also provides
the opt-in quarterly listing/rollover planner, delivery `LiveContract`/`MarketDataRegistration`
projections and `backup --kind delivery-ledger`; remaining delivery follow-ups are tracked in
#66c and #66g below. The #53 `LiveContract` read model is live; only the optional direct-etcd
#53e remains deferred. Options-ledger scale and acceptance evidence is in
[`docs/options/OPTIONS_LEDGER_ACCEPTANCE.md`](./docs/options/OPTIONS_LEDGER_ACCEPTANCE.md).

The cloud-native Kubernetes control plane (`k8s_control_plane/`) manages the `matching.io/v1`
CRDs through the API server with a Lease-elected operator, one-pod-at-a-time rolls,
release/capacity gates, scheduled signed backups and a manager GUI/API. The quickstart lab
(`match-quickstart`) runs the active 14-contract `QQQ-270212` chain on `quick-options-270212`
(its expired `quick-options-261225` template shard was snapshotted into
`OptionLedgerService.status.templateShard` and deleted by the retirement sweep), two spot and two
perp user-range ledger shards, the delivery cells `delivery-btc`/`delivery-eth` with per-cell
worker supervisors, the options ledger, the shared order BFF, market-data service and terminal.
The React terminal
(`trading_terminal/`) is the shared chain-first spot/perp/delivery/options desk; open
live-terminal review follow-ups are #64n–#64o below.

**Working order (2026-12-26).** The active ranked queue contains only unblocked work: the P1
correctness/security/rollout/projection gates (#13a, #7b–#7c, #40a, #20a, #38a), the P2
platform/evidence/product queue (#31, #33, #17, #25, #62g, #62h, #15, #24, #67f–#67i),
and the P3 polish/hardening/enhancement items. Keep the P0 production
gates and blocked/multi-host evidence (#1a/#1c/#1d/#1e, #61a, #9/#10), trigger-gated #12,
benchmark-blocked #32, deferred #34/#43c/#43e/#53e and the #65 forecast in the non-ranked track
below; postponed user-auth items stay out of the queue.

The ledger scale storage implementation (#43c) and the remaining #43e migration/fencing pieces are deferred; the static two-shard spot/perp user-range slice landed on 2026-12-20. The direct-etcd billboard service (#53e) is deferred.
User-management and user-facing authentication work (#1b, #37g, #40b, #18d) is postponed until an
identity service exists. Parent IDs stay stable (`#1`, `#45`, ...); pieces are `#<parent><letter>`,
and a parent closes when every piece closes.

Priority key: **P0** = external-exposure, data-integrity, consensus-safety or known
correctness/security gate; do not expose the service publicly until it is closed. Production-only
P0 gates sit in the non-ranked track until their lab gate can run. **P1** = required for a safe,
operable production cell or a committed product slice; **P2** = important follow-up, evidence,
scale or product-depth work with a working fallback; **P3** = later/optional, hardening or
deferred work. Postponed user-management/auth items use P3 sequencing even when their eventual
production severity is P0/P1. `Rank` is the active working order for unblocked, actionable items;
parked/blocked/deferred/forecast items carry no active rank and do not count as progress in this
lab. `Pri` is production severity. `Lab` says whether the full item can be reproduced on the
single-host OrbStack lab: **yes** = end-to-end, **partial** = a meaningful subset, **no** = needs a
second host, external object storage/CSI or a blocked benchmark, **n/a** = documentation. Product
critical paths are the strategic exception to the lab-only ranking rule: options and delivery
futures are the current product tracks. Within the lab tier: correctness/data integrity, security,
rollout/evidence, performance, then docs/optional.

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

**Priority review (2026-12-22).** Only unblocked, actionable items carry ranks. P1 covers the
correctness/security/rollout/projection gates; P2 covers the platform/evidence/product follow-up
queue; P3 covers optional polish, hardening, deferred experiments and enhancements. Options remains
the top product track, and delivery V1 follow-ups are now tracked explicitly as #66c–#66g; no
unblocked P2/P3 item precedes an unblocked P1 item. The 2026-12-17 live terminal review findings
are consolidated into the open #64 items below. Blocked, trigger-gated, deferred and forecast work
is listed in the non-ranked track after the active table.

**Priority rubric.** `Pri` is the execution priority for the next rounds, not the size of the item
or the strategic weight of its parent:

- **P0** — external-exposure, data-integrity, consensus-safety or known correctness/security
  gate; do not expose the service publicly until it is closed.
- **P1** — required for a safe, operable production cell or a committed product slice; schedule in
  the current or next round. Dependency-gated P1 work stays P1 but waits for its parent.
- **P2** — important follow-up, evidence or product-depth work with a working fallback; schedule
  after P1.
- **P3** — optional, hardening, deferred by decision, or postponed with user management; revisit
  only on the stated trigger.

A parent can be P0/P1 strategically while its next slice is P2 (for example #46/#46g and
#43/#43c/#43e). A child inherits the parent's priority only when it is on the critical path.

**Execution rule.** P0 preempts everything. Otherwise take the lowest rank whose dependencies are
closed; an item waiting on external hardware or identity evidence does not block a lab-verifiable
item behind it. Do not start a P2/P3 item while an unblocked P1 item is available.

# TODO

Last reviewed: 2026-12-27. Working roadmap only; completed work lives in
[`docs/HISTORY.md`](./docs/HISTORY.md) and git history (`git log -- TODO.md`). Measurements remain
in [`docs/PERFORMANCE.md`](./docs/PERFORMANCE.md). See `AGENTS.md` for commands and the current
branch state.

## Current baseline

The engine runs OpenRaft 0.10.2 with a segmented WAL, snapshot v11 and wire v7, exact 18-scale
`Fixed` values, the v11 order-type set with STP and asset-aware fees, a replicated event log,
local-lease reads, bounded admission and Aeron/NATS market-data egress. One process or cluster
trades one symbol; multi-symbol isolation is deployment-level. The quickstart engine shards keep
every-append fsync (`RAFT_WAL_FSYNC_MS=0`) and opt into async WAL (`raft.asyncWal: true`,
`MATCHENGINE_ASYNC_WAL=1`) with `raft.coreWorkers: 2` (`RAFT_CORE_WORKERS=2`).

The spot, perpetual, options and delivery-futures ledgers are separate OpenRaft services:
`ledger/` (wire 7, snapshot 9), `perp_ledger/` (wire 8, snapshot 9), `options_ledger/`
(wire 3, snapshot 5) and `delivery_ledger/` (wire 1, snapshot 1, `MRDLVSNAP`). The spot and perp
ledgers implement order intents, replicated outbox leases, ordered engine-event application,
settlement and the spot escrow bridge.
The ledger gRPC APIs use zero-copy `Bytes` envelopes with a sharded bounded buffer pool,
identical postcard wire versions, and an opt-in `RAFT_CORE_WORKERS` dedicated Raft runtime across
all four ledger binaries (#41c).
Perpetual V1 is live (isolated-margin positions, mark/funding, liquidation/ADL/backstop,
conditionals/routing, workers and the BFF/terminal surface). Options V1 is live: the options
ledger, dynamic market-data discovery, off-ledger pricer/risk service, BFF/Binance-compatible
REST surface, expiry/risk workers, control plane, supervisor family shard, worker supervisors and
the chain-first terminal. Delivery futures V1 is live in the OrbStack lab: `delivery_ledger/`
with inverse/base-coin margin and paged settlement plus dispatcher/ingestor/bridge/mark/expiry/
liquidator/supervisor workers, BFF `Product::Delivery` and native `/delivery/v1` reads, the
terminal Delivery workspace, `DeliveryLedgerService` control-plane cells and per-cell worker
supervisors, and BTC/ETH current + next quarter quickstart contracts. The operator also provides
the opt-in quarterly listing/rollover planner, delivery `LiveContract`/`MarketDataRegistration`
projections and `backup --kind delivery-ledger`; remaining delivery follow-ups are tracked in
#66c and #66g below. The #53 `LiveContract` read model is live; only the optional direct-etcd
#53e remains deferred. Options-ledger scale and acceptance evidence is in
[`docs/options/OPTIONS_LEDGER_ACCEPTANCE.md`](./docs/options/OPTIONS_LEDGER_ACCEPTANCE.md).

The cloud-native Kubernetes control plane (`k8s_control_plane/`) manages the `matching.io/v1`
CRDs through the API server with a Lease-elected operator, one-pod-at-a-time rolls,
release/capacity gates, scheduled signed backups and a manager GUI/API. The quickstart lab
(`match-quickstart`) runs the active 14-contract `QQQ-270212` chain on `quick-options-270212`
(its expired `quick-options-261225` template shard was snapshotted into
`OptionLedgerService.status.templateShard` and deleted by the retirement sweep), two spot and two
perp user-range ledger shards, the delivery cells `delivery-btc`/`delivery-eth` with per-cell
worker supervisors, the options ledger, the shared order BFF, market-data service and terminal.
The React terminal
(`trading_terminal/`) is the shared chain-first spot/perp/delivery/options desk; open
live-terminal review follow-ups are #64n–#64o below.

**Working order (2026-12-26).** The active ranked queue contains only unblocked work: the P1
correctness/security/rollout/projection gates (#13a, #7b–#7c, #40a, #20a, #38a), the P2
platform/evidence/product queue (#31, #33, #17, #25, #62g, #62h, #15, #24, #67f–#67i),
and the P3 polish/hardening/enhancement items. Keep the P0 production
gates and blocked/multi-host evidence (#1a/#1c/#1d/#1e, #61a, #9/#10), trigger-gated #12,
benchmark-blocked #32, deferred #34/#43c/#43e/#53e and the #65 forecast in the non-ranked track
below; postponed user-auth items stay out of the queue.

The ledger scale storage implementation (#43c) and the remaining #43e migration/fencing pieces are deferred; the static two-shard spot/perp user-range slice landed on 2026-12-20. The direct-etcd billboard service (#53e) is deferred.
User-management and user-facing authentication work (#1b, #37g, #40b, #18d) is postponed until an
identity service exists. Parent IDs stay stable (`#1`, `#45`, ...); pieces are `#<parent><letter>`,
and a parent closes when every piece closes.

Priority key: **P0** = external-exposure, data-integrity, consensus-safety or known
correctness/security gate; do not expose the service publicly until it is closed. Production-only
P0 gates sit in the non-ranked track until their lab gate can run. **P1** = required for a safe,
operable production cell or a committed product slice; **P2** = important follow-up, evidence,
scale or product-depth work with a working fallback; **P3** = later/optional, hardening or
deferred work. Postponed user-management/auth items use P3 sequencing even when their eventual
production severity is P0/P1. `Rank` is the active working order for unblocked, actionable items;
parked/blocked/deferred/forecast items carry no active rank and do not count as progress in this
lab. `Pri` is production severity. `Lab` says whether the full item can be reproduced on the
single-host OrbStack lab: **yes** = end-to-end, **partial** = a meaningful subset, **no** = needs a
second host, external object storage/CSI or a blocked benchmark, **n/a** = documentation. Product
critical paths are the strategic exception to the lab-only ranking rule: options and delivery
futures are the current product tracks. Within the lab tier: correctness/data integrity, security,
rollout/evidence, performance, then docs/optional.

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

**Priority review (2026-12-22).** Only unblocked, actionable items carry ranks. P1 covers the
correctness/security/rollout/projection gates; P2 covers the platform/evidence/product follow-up
queue; P3 covers optional polish, hardening, deferred experiments and enhancements. Options remains
the top product track, and delivery V1 follow-ups are now tracked explicitly as #66c–#66g; no
unblocked P2/P3 item precedes an unblocked P1 item. The 2026-12-17 live terminal review findings
are consolidated into the open #64 items below. Blocked, trigger-gated, deferred and forecast work
is listed in the non-ranked track after the active table.

**Priority rubric.** `Pri` is the execution priority for the next rounds, not the size of the item
or the strategic weight of its parent:

- **P0** — external-exposure, data-integrity, consensus-safety or known correctness/security
  gate; do not expose the service publicly until it is closed.
- **P1** — required for a safe, operable production cell or a committed product slice; schedule in
  the current or next round. Dependency-gated P1 work stays P1 but waits for its parent.
- **P2** — important follow-up, evidence or product-depth work with a working fallback; schedule
  after P1.
- **P3** — optional, hardening, deferred by decision, or postponed with user management; revisit
  only on the stated trigger.

A parent can be P0/P1 strategically while its next slice is P2 (for example #46/#46g and
#43/#43c/#43e). A child inherits the parent's priority only when it is on the critical path.

**Execution rule.** P0 preempts everything. Otherwise take the lowest rank whose dependencies are
closed; an item waiting on external hardware or identity evidence does not block a lab-verifiable
item behind it. Do not start a P2/P3 item while an unblocked P1 item is available.

| Rank | Piece | Parent | Pri | Class | Scope | Status | Lab | Notes / sources |
| ---: | ---: | ---: | --- | --- | --- | --- | --- | --- |
| 1 | #13a | #13 | P1 | Feed/Correctness | Aeron image-registration race | open | yes | Concurrent Aeron image registration must be deterministic; the lab has the external-driver IPC/multicast harness. |
| 2 | #7b | #7 | P1 | Security | Restricted/default-deny namespaces and TDengine policy | open | yes | An unlisted namespace must not reach the services; finish the default-deny matrix and add the TDengine policy, paired with #7c. |
| 3 | #7c | #7 | P1 | Security | Namespace-scoped bridge/backup RBAC | open | yes | Bridge/backup tokens must not read unrelated namespaces; namespace-scoped RBAC plus a negative probe. |
| 4 | #40a | #40 | P1 | Security | Ledger service mTLS/auth and permission bits | open | partial | Service-to-service authorization for submit/settle/read/admin; every ledger API rejects an unpermitted caller. |
| 5 | #20a | #20 | P1 | Ops | Automated incompatible-upgrade drill | open | yes | One command for backup/drain/stop/apply/restart/verify/re-enable. #45d's verified bundle/restore and the live #37d matrix are the primitives; #20b/#20c follow. |
| 6 | #38a | #38 | P1 | Scale/Projection | PostgreSQL schema and projector checkpoint | open | partial | Schema/migrations plus projector batch and checkpoint; committed ledger batches project exactly once. Full production verification remains a gate. |
| 7 | #31 | — | P2 | Func/Sec | Archive/replay durability and trade-ID bounds | open | yes | MDS-S03/S04. Object/PVC retention and checksums, replay through the assembler, archive fsync/rotation semantics and collision-free public trade IDs. |
| 8 | #33 | — | P2 | Functional | Aeron leadership-scoped publication lifecycle | open | yes | Close idle publications on leadership loss; embedded-driver test. Real multi-host fabric remains under #10. Source: `MARKET_DATA_PLAN` U10; 2026-12-01 plan review. |
| 9 | #17 | — | P2 | Functional | Archive importer, reconciler and gap-gated reads | open | yes | `docs/HISTORICAL_BARS.md` P2: checksummed import, source reconciliation, audited revisions and `409` over known holes. |
| 10 | #25 | — | P2 | Functional | Ordered pre-trade rule pipeline | open | yes | Typed first-failure-wins halt/blacklist/notional/flow/cancel-ratio/STP policy outside the stateless desk and matching core; rule evaluation must not add blocking per-order service hops (use the `#67a`/`#67c` audit). |
| 11 | #62g | #62 | P2 | Observability | Resilience metrics, alerts and manager degradation truth | partial | yes | Remaining: alerts/panels for quarantine age, history lag/dropped events/bar gaps, BFF probe failures/restarts, pricer source errors/index-feed restarts/stale underlying-mark age and chain 503/fallback request rate, missing-mark warning throttling, worker reconnect failures and terminal data-health/degraded banner state; surface degraded components in manager health instead of green counts; restore the scaled-zero observability stack first. Builds on completed #61m/#64c; coordinates with #15. |
| 12 | #62h | #62 | P2 | Evidence | Resilience fault-injection and recovery soak suite | open | yes | Scripted OrbStack drills for TDengine unavailable/memory pressure, stale or lost external quote feed, BFF health/probe load, ledger voter roll and ingestor restart; add the 2026-12-17 options chain 503/pricer-outage/stale-underlying drill asserting bounded terminal request fanout, REST/last-good fallback and recovery; assert no silent data loss, bounded logs and clean alerts. Builds on completed #18a/#18b/#64c; coordinates with #62g. |
| 13 | #15 | — | P2 | Ops/Perf | Observability integration | open | yes | Remaining: Grafana panels/alerts and manager status for queue bytes, encode CPU, close/decode/source-loss/history counters; wire the `#67a` per-hop latency histograms and load-band data into Grafana panels/alerts; restore the scaled-zero `match-observability` stack first. |
| 14 | #24 | — | P2 | Performance | CRD scale and soak | open | yes | Thousands of symbols/CRs, status churn, API-server/etcd size, informer memory and workqueue latency. |
| 15 | #67f | #67 | P2 | Performance/Order | Event-driven bind waits and order-completion hop removal | partial | yes | Baseline single binds 10.78/10.75/9.64 ms p50 (spot/perp/delivery); amend/cancel 9.2–11.0 ms p50; 10-order batches 10.8/10.2/9.5/10.8 ms p50; `bff_outbox_wait` 6.82/18.87 p50/p99. **2026-12-27 wait2:** added ledger `WaitOrders` applied-sequence watches (single + batch across all four ledgers, `Unimplemented` fallback), preview consumption in the spot dispatcher, shard-first spot ledger ownership, removed amend/cancel re-reads, per-target options ingestor loops; live p50 5.96–6.50 ms single, 6.42–8.33 ms batch. **2026-12-27 finish (`0.0.41-67finish1/3`):** deployed every-append async WAL + `RAFT_CORE_WORKERS=2` on all engine shards, inline WAL page-cache append/`save_committed`, OpenRaft `broadcast_submitted_on_append`, BFF options sequence/chain/backends caches; canonical place bound 9.45/9.02/4.63/5.04 ms (spot/perp include 5 ms REST poll; delivery/options ticket wait), dedicated place_wait 5.29/4.94/4.46/5.31 p50; amend/cancel p50 5.49/4.99/4.93/1.52 and 5.59/4.93/4.51/1.35; batch p50 8.12/7.21/6.92/6.50; `bff_outbox_wait` 4.19/10.49 p50/p99; engine leader `raft_client_write` p50 2.88 ms/p99 6.3–11.5, `wal_fsync` p50 1.18–1.44/p99 3.7–6.8. Target p50 ≤2/p99 ≤5 **not met** on canonical every-append fsync; partial. |
| 16 | #67g | #67 | P2 | Performance/Order | Options order-path latency and server-side batch cancel | partial | yes | Baseline options place HTTP 6.60/10.61 p50/p95, place bound 6.62/10.63, cancel settle 10.81/13.86, batch bound 10.78/15.96, cancel-all 33.01/43.92 (ten sequential DELETEs + polling). **2026-12-27 opt67g4:** native `POST /options/v1/orders/cancel/batch` (1–128 explicit ids across contracts; one `GetOrders` + one `SubmitBatch` per options ledger + `WaitOrders` terminal wait per ledger; per-item `BatchOrderResult`, idempotent/close-only-safe, fallback polling on `Unimplemented`), removed zero-wait bound probe and synchronous entry target-status read; waited place/amend/cancel 5.83/6.25/6.33, batch place 9.28, batch cancel 9.29/14.57 vs old 32.72/65.18. **2026-12-27 finish:** options ledger 5 ms single-flight sequence probe, 100 ms chain coalescing+ETag, shared backends cache and 10 ms JSON TTLs; deployed finish1/3. Dedicated 20 warm accept 1.18/1.34 p50/p99; 80 warm accept 1.45/5.19; cold 4.36/14.92; waited place/amend/cancel 4.94/5.20/5.02 p50 (p99 5.91/6.24/6.10); batch place wait 7.19/16.00; batch cancel 6.95/9.14 p50/p99 vs sequential 30.39/44.96 (canonical 8.69/13.78 with outlier); options engine leader `raft_client_write` p50 2.88/p99 9.44, `wal_fsync` p50 1.31/p99 6.29. Accept p50 met; 20-sample p99 met (80-sample p99 5.19 >5); waited p50 ≤2 and batch cancel p50 ≤5 **not met**; partial. |
| 17 | #67h | #67 | P2 | Performance/Reads | Read/event concurrency and paging-tail latency | partial | yes | Baseline sequential reads 0.68–3.59 ms p50, 16-worker state p50 5.42–5.95/p90 11.35–12.66, spot events p50 10.7–24.5/p90 86–91 at ~160 KB pages. **2026-12-27 67h7:** serialized state/event/backends/options caches, 100-event default pages, parallel state reads, typed options serializers. **2026-12-27 finish (`0.0.41-67finish3`):** front-door nginx upstream HTTP/1.1 keep-alive (no `Connection: close`), 10 ms JSON poll-coalescing TTLs, shared cached backends state between `/api/v1/backends` and full `/api/v1/state`, coalesced 5 ms options sequence probes and 100 ms chain/ETag cache. Canonical httpx sequential p50 state 0.50/perp 0.51/delivery 0.50/options 0.49/book 0.71/events 0.55/backends 0.54/chain 0.51/overview 1.06/mark 0.47 ms; p99 ≤3.5 except backends 10.17 host stall. Raw `http.client` ingress sequential p50 0.23–0.82 ms (fresh spot 1.15; p99 ≤4.67 except fresh 17.6 outlier); 16-worker state spot 11,114 rps at 1.17/2.10/3.42 and perp 10,424 rps at 1.31/2.21/3.17 p50/p90/p99; events spot 7,841 rps at 1.70/2.84/4.30, perp 1.77/3.05, options 1.92/2.84 (raw health floor 1.04/1.84). Canonical httpx 16-worker: state spot 4.43/7.37, perp 5.46/9.23, events 4.80/8.21 p50/p90, but its concurrent `/health` floor is 4.69/8.05 ms (client-bound). Targets met on raw ingress/server path; strict canonical httpx state gate and rare host p99 outliers/overview 1.06 p50 remain; partial. |
| 18 | #67i | #67 | P2 | Performance/Write-tail | Engine/BFF write tail and admission under HFT load | partial | yes | Four-node no-fsync sequential p50 186.8 µs/p99 368.9 µs, but preconnected 512–1,024 in-flight p99 5.76–8.74 ms; open-loop 5k service p99 3.57 ms HTTP/4.26 ms gRPC; BFF inline 5k service p99 11.29 ms. **2026-12-27 67i1:** process-wide multi-thread BFF gRPC runtime, sync client cache, payload move, targeted write-side cache invalidation/bounded JSON caches, engine weighted write admission (`--max-inflight-write-orders` 8192 order units, `in_flight_orders`/`peak_orders`/`order_limit`, HTTP+gRPC weight). **2026-12-27 finish:** async-WAL inline page-cache append/`save_committed`, OpenRaft `broadcast_submitted_on_append`, control-plane `raft.asyncWal`/`coreWorkers` deployed on all engine shards (`RAFT_WAL_FSYNC_MS=0`, `MATCHENGINE_ASYNC_WAL=1`, `RAFT_CORE_WORKERS=2`). Local `e2e` 5k offered/s `RAFT_CORE_WORKERS=2` service p50 1.22/p90 2.75/p99 4.43 ms (from 8.47; `raft_client_write` p50 0.59/p99 2.36), microburst p50 10.73/p99 13.21; 4-node no-fsync preconnected 256/512/1024 p99 3.80/13.87/6.97 ms; 4-node every-append async WAL seq p50 12.08/p99 18.28 ms (79 writes/s, leader `wal_fsync` p50 3.93/p99 12.58); live 3-voter leaders `raft_client_write` p50 2.88/p99 6.3–11.5, `wal_fsync` p50 1.18–1.44/p99 3.7–6.8. Targets 5k p99 ≤1, sustained p99 ≤5 at 512/1024 and durable ≤2 **not met**; partial. |
| 19 | #29 | — | P3 | Security | Lab-only hardening | open | yes | Root/iptables removal and ingress-nginx Secret scope; keep out of production overlays. |
| 20 | #64n | #64 | P3 | Trading-UI/History | Spot/perp trade-history chronological ordering (TMR-09) | open | yes | `/api/v3/myTrades` returns order matches in descending trade-id order across mixed timestamps and the terminal renders as received; sort by time descending or return a time cursor on the BFF, with tests covering mixed timestamps. Source: TMR-09. |
| 21 | #64o | #64 | P3 | Ops/Demo | Quickstart demo simulator user-ID isolation and clean-demo-user documentation (P1-3) | open | yes | External `liquidity-rs` simulators use user 1/2/3 and `recover_stale_orders` cancels open orders for `SIM_USER_ID`, so default demo user 1 sees bot orders cancelled/amended and flooded notifications; move simulators to dedicated IDs (e.g. 9001–9003), scope stale-order recovery to bot client ids, reserve 1–4 for traders and document a clean demo user. External repo change plus quickstart seed/docs note. Source: experience P1-3. |
| 22 | #61q | #61 | P3 | Ops-Console | Control-plane accessibility, focus and dialog semantics (OPS-17) | open | yes | Role=dialog/aria-modal/focus trap+restore for modals, fix nav aria semantics, add reduced-motion support, wrap tables and improve small-screen behavior. Review OPS-17. |
| 23 | #61p | #61 | P3 | Ops-Console | Console proxy depth: /ready, metrics summary, pod selection, action-log shipping (OPS-16) | open | yes | Expose selected read-only `/ready`/metrics summaries through the proxy, ship persisted console action logs to an external sink, allow pod selection per process and tighten per-kind whitelists. Review OPS-16. |
| 24 | #61r | #61 | P3 | Ops-Console | Operator workflow enhancements (OPS-18) | open | yes | Cell overview/health wall, global search/filter, bulk guarded actions with per-item results, change history/rollback, config diff, secret-reference preflight and SSE live updates. Review OPS-18. |
| 25 | #60s | #60 | P3 | Trading-UI | Terminal enhancement suite: charting, analytics, order types, MM workflows and options combos | open | partial | 2026-12-22 landed: chart MA/EMA/BOLL/VWAP overlays with persisted toggles and OHLCV crosshair legend, mark/index lines, fullscreen, 30m interval and accessible data table; option direct contract search and favorite strikes/filter; wallet hide-zero balances and copy transfer IDs. Remaining: Terminal review Phase 3 enhancements plus the 2026-12-17 report backlogs: indicators/drawings/alerts/multi-layout/compare, depth/heatmap and deeper book levels/grouping presets/show-more levels/cumulative Total-vs-Notional labels/sticky mobile ladder, trade analytics, one-click trading/keyboard submit, order-type parity (STP, trailing, peg, market-to-limit, spot OCO, last-price perp triggers/STOP_MARKET/TAKE_PROFIT_MARKET, GTD presets; align ticket support with advertised exchangeInfo types), position management (partial/limit close, inline TP/SL edit, per-position margin, realized PnL, leverage/margin-mode edit, reduce-only prefill; options partial close/manual exercise when supported), options strategy batch-leg execution/combos, chain-row amend/cancel hover actions, watchlist/favourite strikes, cross-expiry all view, Greeks toggle/normalization, payoff/exercise/close-at-expiry hints, recent trades/book-depth aggregation, direct contract search, richer history filters/export, expiry countdown/auto-switch/settled history, wallet valuation/hide-zero/copy IDs/export-import/direct perp↔options route progress/optional deposits-withdrawals, per-user/target notification buckets, browser notification/webhook, MM alert grouping/mute/fill-size thresholds/sound coalescing, session/build-update persistence, chart a11y alternatives, MM bulk cancel/select/flatten, quote controls (post-only default, bps offset, mass amend, pause quoting), risk dashboard (net Greeks by expiry, aggregate margin/free collateral/stress loss), mobile bottom dock/card rows/calls-puts toggle/landscape; fee-tier preview and localization. The 2026-12-17 report backlog is folded into this item. |
| 26 | #63n | #63 | P3 | Optional | BFF and market-data enhancement suite | open | partial | Remaining optional slices: WebSocket trading API, OCO/order lists, MMP (MMP/pre-margin evaluation coordinates `#67d`), portfolio/SPAN margin views (coordinate #46g D19), richer options risk analytics and full Binance SDK auth/signing (postponed under #37g/#1b), plus 2026-12-17 report protocol backlog: deeper depth defaults, ETag/304 adoption for discovery/chain polling and options-mark history analytics. Source: interface review §5; live-terminal reports. |
| 27 | #28 | — | P3 | Docs | GUI, automation, federation and operator runbooks | open | partial | Remaining order-system forms/actions, migration forms, filters/pagination/diffs/SSE, CLI/OpenAPI/admission surface, multi-cell projection and capacity/DR troubleshooting docs. |
| 28 | #30 | — | P3 | Optional | Engine optional work | open | partial | Remaining: wire negotiation, config exposure, benchmarks/callbacks, transport experiments, backpressure, async-WAL productionization, binary/ITCH/compressed payloads and genuinely required product extensions; evaluate SBE/protobuf edge and compact binary/public-private market-data ideas using the `#67a` attribution, keeping JSON/REST/WS breadth and TLS. |
| 29 | #27 | — | P3 | Performance | Deferred performance experiments | open | yes | F4b/F6/F7/F8 and A4/B3/B4, plus responder/follower-apply/save-committed measurement gaps. Bench first; use the `#67a`/`#67b` per-hop and load-band harness; do not repeat the reverted inline fill buffer, arena allocator, or losing bucket/sorted-vector prototypes without a new measured hypothesis. |
| 30 | #66g | #66 | P3 | Delivery/Mark | Delivery SMA-basis and multi-venue USD index refinement | open | yes | Implement 30-second SMA basis and multi-venue USD index aggregation for `delivery-mark`; current V1 mark equals the Binance spot index proxy in live mode (`mockIndex` only for offline mode; live failures are unhealthy and not checkpointed). |
| 31 | #66c | #66 | P3 | Delivery/Hardening | Delivery futures Phase 4 hardening | open | yes | Scale/perf/soak, failure/restart drills, quickstart expiry/settlement/rollover demo, optional Binance `/dapi/v1` compatibility, shared extraction cleanup and acceptance evidence. |
| 32 | #67b | — | P3 | Performance/Evidence | Tail-oriented load-band and microburst regression suite | open | yes | Deterministic load-band/microburst/matched-load replays, a separate load-generator process, and a pinned/manual report for P99.9/max/worst-second recovery; keep shared CI gates on deterministic algorithmic/allocation bounds and document A/B symmetry for BFF replicas/voters. Source: `docs/DERIBIT_LATENCY_INVESTIGATION.md` §4.2–§4.4, §9.3 step 7.
| 33 | #67d | — | P3 | Product/Performance | Pre-margin/risk-bypass product evaluation (MMP-like) | open | partial | Measure per-request margin/stress/risk cost; evaluate bounded pre-collateralization/pre-held holds and market-maker eligibility with explicit freeze/cancel/breach semantics; keep ledger-authoritative risk and replay determinism; measure spreads/depth/fill/implementation shortfall as well as latency; no generic speed bump or default risk weakening. Coordinates `#63n` MMP, `#25` pre-trade rules and `#46g` D19. Source: `docs/DERIBIT_LATENCY_INVESTIGATION.md` §4.5, §9.3 steps 3/8.
| 34 | #67e | — | P3 | Deployment/Performance | Low-latency deployment profile validation | open | partial | Optional opt-in Linux/Kubernetes profile for dedicated engine/ledger cells (dedicated node pool/Guaranteed QoS, static CPU manager/pinning and IRQ isolation guidance, placement/topology trade-offs) with measured pinned benchmark evidence; do not change defaults, promise cloud microsecond parity or remove TLS/DR guarantees; bare-metal/PTP workflow remains `#10`. Source: `docs/DERIBIT_LATENCY_INVESTIGATION.md` §9.3 step 4, §5.4.
| 35 | #67k | #67 | P3 | Performance/Durability | Durable write path and WAL fsync tail | open | partial | Profile B single-node every-append is 262 writes/s with p50/p99 3.9/5.0 ms and fsync ~97% of sequential latency; 10 ms periodic p99 2.2–3.0 ms; 2026-12-27 local four-node every-append async WAL (`RAFT_CORE_WORKERS=2`) sequential 79 writes/s p50/p99 12.08/18.28 ms (leader `wal_fsync` p50 3.93/p99 12.58, follower p50 9.44/p99 18.87–20.97); live three-voter async-WAL leaders `wal_fsync` p50 1.31–1.44/p99 3.67–6.82 ms. Measure four-voter durable modes on Linux/NVMe; target durable p99 ≤2 ms without weakening the four-voter contract. |
| 36 | #67l | #67 | P3 | Performance/Scale | Options-ledger 1M-position apply/risk tail | open | partial | Overlapping apply COW copy 2.59 ms at 100k → 88–152 ms at 1M; 128-contract risk sweep 25.7 → 313.9 ms; snapshot encode 206.9 ms / restore 829.2 ms. Move COW/risk/snapshot work off the apply hot path; target apply p99 ≤100 µs and no >1 ms apply stall at 1M positions. |
| 37 | #67m | #67 | P3 | Performance/Market-data | Market-data end-to-end latency and fan-out efficiency | open | partial | Current evidence is throughput/bytes/RSS only (158–186k frames/s at 16–64 clients; 4,096×4 mixed 702,258 frames/5 s at ~6.5 cores and 764–969 MiB; public/private ordering median −36 µs) with no publish→Aeron/NATS→WebSocket p50/p99. Add wire-timestamp histograms under load/microburst; target lab p50 ≤500 µs/p99 ≤2 ms and bounded-queue recovery; reduce fan-out copies/CPU. |
The active table is **0 P0 (lab-ranked), 6 P1, 12 P2 and 19 P3** items. #62g is partial and its
note lists only the remaining work. Ranked rows point at the Round-sized work breakdown below for
active pieces and the open #64 items.

Behind the active queue, once their parents land: **#20b/#20c** (P1) after #20a;
**#38b–#38e** (P1) after #38a; **#40c** (P1) after #40a; **#39c** (P1) after #38. #46g compliance
is P3 postponed. Delivery follow-ups #66c and #66g are ranked above; the remaining unranked work is
the non-ranked track below and the deferred sections.

### Non-ranked track: production gates, blocked and deferred work

These items remain real work but do not consume active ranks until their trigger or dependency is
met. User-facing authentication (#1b/#37g/#40b/#18d) remains in the postponed table above.

| Piece | Parent | Pri | Class | State / trigger | Notes / sources |
| ---: | ---: | --- | --- | --- | --- |
| #1a | #1 | P0 | Security | production gate | Internal identity/TLS for engine HTTP/gRPC, ledger API/Raft, BFF and market-data services, including certificate issuance/rotation; done when a lab run rejects unauthenticated peers and a rotation drill keeps traffic healthy. |
| #1c | #1 | P0 | Security | production gate | Console/desk browser hardening: CSP, nonce CSRF, redirect/URL policy, long-poll admission and console-proxy auth (the proxy-auth part waits for postponed #1b); done when the abuse probes pass. |
| #1d | #1 | P0 | Security | production gate | Secret management and transport TLS for TDengine, Grafana, NATS and backup credentials; done when no manifest contains a literal credential and a rotation drill succeeds. |
| #1e | #1 | P0 | Security | production gate | Destructive-action approvals and audit for transfer-leader, snapshot, purge-log, rebind, cancel-intent and quarantine; done when the audit chain verifies and approval/denial paths are tested. |
| #61a | #61 | P0 | Security | production gate | OIDC+PKCE/RBAC/TLS, session+CSRF, internal-only listener and authenticated actor attribution for manager and console actions; overlaps #1a/#1c/#1d/#1e. |
| #9 | — | P1 | Ops | blocked here | Real object-storage cycle, real registry/digest pull and CSI snapshot drill. |
| #10 | — | P1 | Evidence | blocked here | Second host, Linux four-voter read/write and lease A/B, real clock drift/PTP or bounded clock sync, passive/eBPF/hardware per-hop timestamp capture, Aeron multicast, cgroup v2 isolation and pinned low-latency bare-metal profile validation (`#67a` harness / `#67e` profile). |
| #12 | — | P2 (P1 on trigger) | Deferred | secured public edge + second non-Rust client or automated cutover | Public gateway integration; keep keyed retries and typed leader redirects; do not build A/F speculatively. |
| #34 | — | P3 | Deferred | native quote-volume consumer or next wire break | Bar `quote_volume`/wire v8 residual; the service derives kline `q` from trades today. |
| #32 | — | P3 | Optional | benchmark trigger | Optional Aeron profiles only if NATS misses the latency target and multi-node CNI/VPC tests pass. |
| #43c/#43e | #43 | P3 | Deferred | 80% envelope, storage incident, multi-cell need or scheduled phase | Remaining RocksDB `LedgerStore`, replicated catalog/fencing/receipts, router journal and shadow-cell migration; see Deferred section. |
| #53e | #53 | P3 | Deferred | direct-etcd need | Direct-etcd billboard service remains deferred. |
| #65a–#65d | #65 | P2 | Forecast | scheduled product phase | Options expiry/settlement forecast; not part of the active queue until scheduled. |
| #65e–#65g | #65 | P3 | Forecast | scheduled product phase | Options combo/American/portfolio trade candidate slate. |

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
The `#46a` V1 design sign-off is complete (2026-12-22): all D1–D21 decisions are recorded in the
versioned [`perp-v1.0` spec](./docs/perp/PERPETUAL_V1_CONTRACT.md) and the
[`V1 capacity budget`](./docs/perp/PERPETUAL_CAPACITY_BUDGET.md) is published. Remaining #46 work
is deferred: remaining user-range routing/migration pieces (graded close-only, router
journal/migration; the static two-shard slice landed with #43e), D19 portfolio margin (P3) and
compliance/KYC residuals (postponed with user management). #46c's external-oracle evidence remains
lab-limited.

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

**#66 — delivery futures (V1 implemented end to end in the OrbStack lab; remaining follow-ups #66c/#66g)**
The COIN-M-style inverse quarterly delivery-futures design is in
[`docs/delivery/README.md`](./docs/delivery/README.md) and
[`docs/delivery/DELIVERY_FUTURES_DESIGN.md`](./docs/delivery/DELIVERY_FUTURES_DESIGN.md).
V1 includes `delivery_ledger/` (wire v1 / snapshot v1, inverse math, lifecycle, paged settlement,
ledger + dispatcher/ingestor/bridge/mark/expiry/liquidator/supervisor binaries), `OrderSystem`
`Product::Delivery` with inverse economics and native `/delivery/v1` reads, terminal Delivery
workspace, `DeliveryLedgerService` control-plane cell/render/status/validation, delivery targets
for `OrderSystem`, and a quickstart lab with BTC/ETH current + next quarter contracts, one packed
supervisor engine shard, per-cell worker supervisors and live Binance spot-index marks
(`mockIndex` is offline-only; live failures publish unhealthy marks). Post-V1 live safety fixes
(2026-12-22) also make reduce-only delivery tickets/conditionals/amends hold only the base-coin fee
reserve, reject live mock-only/empty-source marks and `maxMarkDeviationBps` jumps at the BFF and
checkpoint gates, and label the delivery ledger console as Delivery futures.

- **#66a (done)** — Phase 2 engine/BFF/risk vertical slice: `delivery-dispatcher`,
  `delivery-ingestor`, `delivery-bridge`, `delivery-mark` (rolling 1,800-sample window, live spot
  index with unhealthy-on-failure and offline-only mockIndex; V1 mark equals index), `delivery-liquidator`,
  `order_system/src/delivery_flow.rs`, `Product::Delivery`/target wiring, `delivery_api.rs` and
  quickstart bridge/order flows.
- **#66b (done)** — Phase 3 expiry/control-plane/terminal base landed: `delivery-expiry` and
  `delivery-worker-supervisor`, `DeliveryLedgerService` CRD/model/render/status/catalog/API,
  `OrderSystem` delivery targets, native `/delivery/v1`, terminal delivery mode and per-cell
  quickstart migration. The remaining follow-ups were split out to #66c–#66g (#66d–#66f landed
  2026-12-22).
- **#66c (P3; open)** — Phase 4 hardening: scale/perf/soak, failure drills, quickstart
  expiry/settlement/rollover demo, optional `/dapi/v1` compatibility, shared extraction cleanup
  and acceptance evidence; reuse `#67b` tail/load-band reporting where relevant.
- **#66d (done)** — Quarterly delivery listing/rollover planner in the operator: pure
  `delivery_plan` computes last-Friday Mar/Jun/Sep/Dec UTC expiries and deterministic
  contract/symbol ids, dated slugs and supervisor slots; `delivery_chain` materializes current +
  next quarter `TradingSymbol`/`SymbolDeployment`/`SymbolRoute`, patches
  `DeliveryLedgerService.spec.contracts` for alias rollover and retires obsolete generated objects.
  Static contracts remain supported when `spec.listing` is absent/disabled.
- **#66e (done)** — Delivery `LiveContract` (`LiveProduct::Delivery`) and per-contract
  `MarketDataRegistration` projections with feed-ready status; the market-data renderer derives
  delivery mark sources and egress from delivery cells; quickstart delivery shard pins the
  registry prefix and no longer lists delivery feed groups/mark sources explicitly.
- **#66f (done)** — Delivery backup/restore kind: `backup --kind delivery-ledger` selects
  `match-delivery-ledger` PVCs and catalog objects, accepts `delivery` aliases, validates/verifies
  `MRDLVSNAP` snapshot bundles and supports restore drills; CLI/API/status/tests/docs updated.
- **#66g (P3; open)** — Delivery mark refinement: 30-second SMA basis and multi-venue USD index
  aggregation for `delivery-mark`; V1 currently publishes the Binance spot index proxy in live
  mode (offline-only per-contract `mockIndex`).

**#67 — latency measurement, tail budgets and hot-path performance (P2/P3;
[`docs/DERIBIT_LATENCY_INVESTIGATION.md`](./docs/DERIBIT_LATENCY_INVESTIGATION.md))**
Public-source review of Deribit's Starbase gateway/engine study. Its measured delta isolates the
order-entry/gateway migration (the pre-window already used Starbase matching) and publishes no
P99.9, per-hop breakdown, replication/consensus path or market-quality outcome; our baselines
remain in [`docs/PERFORMANCE.md`](./docs/PERFORMANCE.md). Adopt tail-shape/per-hop measurement
discipline and hot-path audits, not exchange-side headline ratios or arrangement choices:

- **#67b (P3; open)** — Tail-oriented load-band/microburst regression suite with a separate
  load-generator process; pinned/manual P99.9/max report while shared CI keeps deterministic
  gates. Cross-refs `#66c/#24/#62h`.
- **#67d (P3; open)** — Pre-margin/risk-bypass product evaluation (MMP-like) with explicit
  freeze/cancel/breach semantics and market-quality metrics; coordinates `#63n`/`#25`/`#46g D19`.
  No generic speed bump or default risk weakening.
- **#67e (P3; open)** — Optional low-latency deployment profile validation (dedicated node pool/
  Guaranteed QoS, CPU pinning/IRQ guidance, placement trade-offs) with pinned benchmark evidence;
  no default profile change, TLS removal or multi-AZ/DR guarantee weakening; bare-metal `#10`.
- **HFT-readiness gap audit (2026-12-26; [`docs/PERFORMANCE.md`](./PERFORMANCE.md)).** Current
  live order-API results are millisecond-class, not HFT-ready: single effective binds are
  **10.78 / 10.75 / 9.64 ms p50** (spot/perp/delivery; p95 14.77 / 18.47 / 13.83 ms), amend/cancel
  **9.2–11.0 ms p50** (p95 up to 20.6 ms), 10-order server-wait batches **10.8 / 10.2 / 9.5 /
  10.8 ms p50** (spot/perp/delivery/options; p95 up to 15.96 ms), and `bff_outbox_wait`
  **6.82 ms p50 / 10.49 p90 / 18.87 p99**. Reads are 0.68–3.59 ms p50; 16-worker state is
  5.42–5.95 ms p50 / 11.35–12.66 ms p90; spot events are 10.7–24.5 ms p50 / 86–91 ms p90 at
  339–430 rps; options place HTTP is 6.60 ms p50/10.61 p95 and options cancel-all is
  33.01 ms p50/43.92 p95 from ten sequential DELETEs. Wider tails: four-node no-fsync sequential
  is strong (186.8 µs p50/368.9 µs p99) but preconnected 512–1,024 in-flight p99 is 5.76–8.74 ms;
  engine open-loop 5,000 writes/s service p99 is 3.57 ms HTTP/4.26 ms gRPC; BFF inline 5,000/s
  p99 is 11.29 ms (p99.9 16.96 ms); Profile B durable single-node writes are 262/s at
  3.9/5.0 ms p50/p99.
  **Proposed lab gates** (single-host OrbStack, not multi-host/exchange-side parity; external/PTP
  evidence remains #10): immediate HTTP accept p50 ≤1 ms/p99 ≤5 ms; waited single/batch bind
  p50 ≤2 ms/p99 ≤5 ms; sequential read p50 ≤1 ms/p99 ≤5 ms; 16-worker state p50 ≤2 ms/p90 ≤5 ms;
  events p50 ≤5 ms/p90 ≤20 ms; options place p50 ≤2 ms/p99 ≤5 ms and batch cancel-all p50 ≤5 ms/
  p99 ≤10 ms; 5,000 offered/s engine/BFF service p99 ≤1 ms; sustained four-voter writes p99 ≤5 ms
  at peak admitted throughput; durable four-voter writes p99 ≤2 ms on Linux/NVMe; market-data
  publish→subscriber p50 ≤500 µs/p99 ≤2 ms; options 1M-position apply p99 ≤100 µs with no
  >1 ms apply stall. Treat these as tuning gates until validated by #67b/#67e/#10.
- **#67f (P2; partial) — Event-driven bind waits and order-completion hop removal.** Original
  root cause of the 9–11 ms waited paths was the ledger reserve → dispatcher claim/engine write →
  router ingest → BFF wait chain plus BFF polling (`wait_delay` and coalesced `GetOrders`).
  **2026-12-27 landed** (deployed `0.0.41-wait2`, evidence in `docs/HISTORY.md` and
  `docs/PERFORMANCE.md`): additive ledger `WaitOrders` applied-sequence watches replace all BFF
  single/batch polling (with `Unimplemented` polling fallback and unchanged wire/snapshot
  versions), `ensure_read_seq` wakes on the watch, the spot dispatcher consumes the
  `AwaitPending` preview directly, spot ledger-only cancel/amend avoid engine owner/symbol reads,
  the spot amend re-read and options cancel re-read are removed, and the options `--targets`
  ingestor runs per-target long-poll loops (fixing waited amend). Live p50/p99 improved to
  5.96–6.50/7.28–8.19 ms single and 6.42–8.33/8.06–11.81 ms batch; controlled `bff_outbox_wait`
  p50/p99 5.24/7.86 ms. **2026-12-27 finish follow-up** (deployed `0.0.41-67finish1` engines /
  `0.0.41-67finish3` BFF; evidence in `docs/HISTORY.md` and `docs/PERFORMANCE.md`): every-append
  async WAL on all engine shards (`raft.asyncWal: true`, `RAFT_CORE_WORKERS=2`,
  `broadcast_submitted_on_append`), inline page-cache WAL append/`save_committed`, and coalesced
  BFF options/backends/state caches reduced canonical waited place bounds to
  9.45/9.02/4.63/5.04 ms spot/perp/delivery/options (spot/perp include the 5 ms REST poll);
  dedicated 20-cycle place/amend/cancel p50/p99: spot 5.29/12.49, 5.61/9.30, 5.54/8.52; perp
  4.94/6.99, 5.82/7.50, 5.65/12.90; delivery 4.46/6.33, 4.43/7.15, 4.51/11.25; options
  5.31/8.09, 5.96/8.86, 5.81/8.07 ms; batches p50/p99 8.12/10.22 spot, 7.21/9.81 perp,
  6.92/16.32 delivery, 6.50/14.08 options; `bff_outbox_wait` 4.19/7.34/10.49 p50/p90/p99;
  engine leaders now report `raft_client_write` p50 2.88 ms/p99 6.3–11.5 ms and `wal_fsync`
  p50 1.18–1.44/p99 3.7–6.8 ms. **Remaining:** single/batch p50 ≤2 ms/p99 ≤5 ms and
  `bff_outbox_wait` p99 ≤5 ms are still not met on the canonical every-append fsync profile
  because of the engine fsync/quorum floor plus serial ledger claim/bind writes; closing the
  gate needs a durability-profile decision or Linux/NVMe write-tail work. Keep timeouts,
  read-your-writes barriers, `Unimplemented` fallback, ordering/rejection semantics and 202
  accept latency unchanged.
- **#67g (P2; partial) — Options order-path parity and server-side batch cancel.** **2026-12-27
  landed:** native `POST /options/v1/orders/cancel/batch` (1–128 unique explicit order ids with
  optional per-item/top-level `symbol`/`target`, `wait_ms` ≤2 s; one `GetOrders` read and one
  `SubmitBatch` of `CancelOptionIntent` per options ledger, one `WaitOrders` terminal/cancel-dead
  watch per ledger, per-item `BatchOrderResult` in request order, item-local unknown/foreign/
  symbol-mismatch errors, idempotent terminal rows, cancel allowed in close-only, legacy
  polling fallback on `Unimplemented`; dispatcher batches engine cancels per target). The
  liquidity-rs benchmark's ten sequential DELETEs + terminal polling now calls this route. Options
  placement skips the follow-up bound probe for a fresh `wait_ms=0` acceptance and relies on the
  ledger reserve for the target close-only gate instead of a synchronous entry read (contract
  spec cache retained; ledger still checks contract/status/terms/target gates before any hold).
  **Measured** (deployed `0.0.41-opt67g4`, trade_sim paused): steady 80-sample HTTP accept p50
  1.419/p99 3.775 ms (meets ≤2/≤5; cold >350 ms idle 3.4/5.5 ms due contract read + host wake);
  waited place/amend/cancel p50 5.83/6.25/6.33 ms, batch place wait p50 9.28 ms; new batch
  cancel p50 9.29/p99 14.57 ms vs old sequential 32.72/65.18 ms (3.5× p50, 4.5× p99).
  **2026-12-27 finish follow-up** (deployed `0.0.41-67finish1/3`): options ledger 5 ms
  single-flight sequence probe, 100 ms chain coalescing + ETag, shared backends resolved cache
  and 10 ms JSON poll TTLs; with async-WAL engines deduplicated 20-sample warm accept 1.182/1.341
  ms p50/p99, 80-sample warm accept 1.446/5.193 p50/p99, cold >350 ms 4.355/14.916; waited
  place/amend/cancel p50/p99 4.938/5.907, 5.204/6.242, 5.018/6.103; batch place wait 7.185/16.003;
  native batch cancel 6.952/9.142 ms p50/p99 (canonical run 8.69/13.78 with host outlier) vs old
  sequential 30.387/44.962; options engine leader `raft_client_write` p50 2.88/p99 9.44 ms,
  `wal_fsync` p50 1.31/p99 6.29 ms. **Remaining:** accept p50 is met and 20-sample p99 is met,
  but 80-sample p99 is 5.19 ms (>5), waited place/amend/cancel p50 ≤2 ms and batch-cancel p50
  ≤5 ms are not met because the every-append fsync/quorum floor and ledger claim/terminal-batch
  writes remain serial; closing needs a durability-profile decision or #67i write-tail work.
  Keep idempotency, close-only and margin/hold gates unchanged.
- **#67h (P2; partial) — Read and event-paging concurrency tail.** Reduced sequential read p50
  from 0.68–3.59 ms and 16-worker state/event tails from 5.42–5.95/11.35–12.66 and
  10.7–24.5/86–91 ms via serialized compact/full state and 10 ms events caches (now 10 ms TTLs),
  100-event default pages, parallel state assembly, coalesced options sequence probes (5 ms),
  chain ETag cache (100 ms), shared resolved backends state and typed options serializers, plus
  front-door nginx upstream HTTP/1.1 keep-alive (removes per-request `Connection: close`).
  **2026-12-27 finish measurements** (`0.0.41-67finish1/3`, bots stopped, probe user 3): canonical
  `httpx` sequential p50 0.47–1.06 ms for state/book/events/assets/backends/chain/mark (overview
  1.062, fresh state 0.912–0.931 max; p99 ≤3.5 ms except backends 10.17 host stall); raw
  `http.client` ingress sequential p50 0.23–0.82 ms (fresh state 1.15; p99 ≤4.67 except fresh
  17.60 host stall). Raw ingress 16-worker state spot 11,114 rps at 1.17/2.10 ms p50/p90 (p99
  3.42), perp 10,424 rps at 1.31/2.21 (p99 3.17); events spot 7,841 rps at 1.70/2.84, perp
  1.77/3.05, options 1.92/2.84 (raw health floor 1.04/1.84). Canonical `httpx` 16-worker state
  spot 3,126 rps at 4.43/7.37, perp 2,432 rps at 5.46/9.23, events 4.80/8.21 — at the same
  harness's concurrent `/health` floor 4.69/8.05 ms (2,923 rps), so that path is Python-client
  bound rather than server-bound. **Remaining:** strict canonical `httpx` state gate and rare
  host p99 outliers / options overview 1.06 ms p50 remain; partial.
- **#67i (P2; partial) — Engine/BFF write tail and admission at HFT load.** Added the
  process-wide multi-thread BFF gRPC transport runtime, sync client cache, payload move, targeted
  write-cache invalidation, bounded JSON caches and weighted write admission (8,192 order units,
  HTTP+gRPC, `/admission/status`), then in the finish pass added async-WAL inline page-cache
  append/`save_committed`, OpenRaft `broadcast_submitted_on_append`, and control-plane
  `raft.asyncWal`/`coreWorkers` (all quickstart engine shards now every-append async WAL with
  `RAFT_CORE_WORKERS=2`). Local single-node no-fsync `e2e` 5k offered/s with
  `RAFT_CORE_WORKERS=2`: service p50 1.223/p90 2.749/p99 4.431 ms (from 8.47 ms), `raft_client_write`
  p50 590 µs/p99 2.36 ms; four-node no-fsync preconnected 256/512/1024 in flight p99
  3.80/13.87/6.97 ms (median 87,877/84,657/97,919 writes/s); four-node every-append async WAL
  sequential 79 writes/s p50 12.08/p99 18.28 ms (leader `wal_fsync` p50 3.93/p99 12.58 ms);
  live three-voter leaders `raft_client_write` p50 2.88/p99 6.3–11.5 ms, `wal_fsync` p50
  1.18–1.44/p99 3.7–6.8 ms. **Remaining:** 5k service p99 ≤1 ms, sustained peak-admitted p99
  ≤5 ms at 512/1024 in flight and durable p99 ≤2 ms are not met; needs a separate pinned host
  (#67b/#67e) and further OpenRaft/WAL group-commit work. Partial.
- **#67k (P3; open) — Durable write path and WAL fsync tail.** Profile B single-node every-append
  is 262 writes/s with p50/p99 3.9/5.0 ms (fsync ~97% of sequential latency); 10 ms periodic gets
  p99 2.2–3.0 ms but is still lossy. 2026-12-27 local four-node every-append async WAL
  (`RAFT_CORE_WORKERS=2`) measured 79 writes/s, sequential p50 12.08/p99 18.28 ms (leader
  `wal_fsync` p50 3.93/p99 12.58, followers 9.44/18.87–20.97), concurrent 100×32 batches 81,769
  orders/s; live three-voter async-WAL leaders report `wal_fsync` p50 1.31–1.44/p99 3.67–6.82 ms.
  Measure four-voter durable modes on Linux/NVMe; optimize group commit/fsync pipelining without
  weakening the four-voter durable contract; target durable p99 ≤2 ms (or publish explicit
  durability-profile gates if hardware-bound).
- **#67l (P3; open) — Options-ledger 1M-position apply/risk tail.** At 1M positions, overlapping
  apply COW copy is 88–152 ms (2.59 ms at 100k), 128-contract risk sweep 313.9 ms (25.7 ms at
  100k), snapshot encode+write 206.9 ms and restore 829.2 ms. Move COW/risk/snapshot work off the
  apply hot path (incremental/chunked state, indexed sweeps, snapshot staging) and target apply
  p99 ≤100 µs with no >1 ms apply stall at 1M positions.
- **#67m (P3; open) — Market-data end-to-end latency and fan-out efficiency.** Current evidence
  covers throughput/bytes/memory (158–186k frames/s at 16–64 clients; 4,096×4 mixed 702,258
  frames over 5 s at ~6.5 cores and 764–969 MiB; public/private ordering public first by median
  ~36 µs) but not publish→Aeron/NATS→WebSocket latency under load. Add wire-timestamp histograms
  and microburst runs on real transports; target lab p50 ≤500 µs/p99 ≤2 ms with bounded-queue
  recovery, and reduce fan-out copies/CPU (shared `Bytes`, conflation/byte-budget tuning) without
  weakening gap/dedup semantics.

**#64 — live terminal trader/market-maker review follow-ups (P2/P3; 2026-12-17 reviews)**
Open review follow-ups are #64n–#64o below. Environment noise (pod rolls/503 bursts, test-account
limits, simulator IDs) is out of scope except #64o; the multi-leg strategy workspace is
analysis-only by design (enhancement #60s).

- **#64n (P3; open)** — Spot/perp trade-history chronological ordering: `/api/v3/myTrades` returns
  descending trade-id order across mixed timestamps; sort by time descending or add a BFF time
  cursor, with ordering tests. Source: TMR-09.
- **#64o (P3; open)** — Quickstart demo simulator user-ID isolation and clean-demo-user docs:
  external `liquidity-rs` bots use user 1/2/3 and `recover_stale_orders` cancels open orders for
  `SIM_USER_ID`; move bots to dedicated IDs (e.g. 9001–9003), scope stale-order recovery to bot
  client ids, reserve 1–4 for traders and document a clean demo user in this repo's quickstart
  docs/seeding. Source: experience P1-3.

**#61 — control-plane operator review follow-ups (P0/P1/P2/P3; [`docs/CONTROL_PLANE_OPERATOR_REVIEW.md`](./docs/CONTROL_PLANE_OPERATOR_REVIEW.md))**
Open operator-review pieces: #61a is the production authentication gate; #61p–#61r are
lab-verifiable follow-ups. #61j–#61o (OPS-10–OPS-15) are complete and recorded in HISTORY.

- **#61a (P0; open, overlaps #1a/#1c/#1d/#1e; production gate not lab-ranked)** — OPS-01: OIDC+PKCE/RBAC/TLS, session+CSRF, internal-only listener and authenticated actor attribution for manager and console actions.
- **#61p (P3; open)** — OPS-16: proxy `/ready`/metrics summaries, pod selection, shipping persisted console action logs to an external sink and tightening per-kind whitelists.
- **#61q (P3; open)** — OPS-17: dialog role/aria-modal/focus trap, nav aria semantics, reduced motion, table wrappers and responsive polish.
- **#61r (P3; open)** — OPS-18: cell health wall, global search/filter, bulk guarded actions, change history/rollback, config diff, secret preflight and SSE updates.

**#62 — runtime resilience and degradation follow-ups (P2; OrbStack health sweep 2026-12-15)**
Open/partial residuals from the 2026-12-15 `match-quickstart` health sweep:

- **#62g (P2; partial, builds on completed #61m/#64c; coordinates with #15)** — Resilience metrics, alerts and manager degradation truth: remaining are alerts/panels for quarantine age, history lag/dropped events/bar gaps, BFF probe failures/restarts, pricer source errors/index-feed restarts/stale underlying-mark age and chain 503/fallback request rate, missing-mark warning throttling, worker reconnect failures and terminal data-health/degraded banner state, manager health degradation truth, and restoring the scaled-zero observability stack.
- **#62h (P2; open, builds on completed #18a/#18b/#64c; coordinates with #62g)** — Resilience fault-injection and recovery soak suite: scripted OrbStack drills for TDengine unavailable/memory pressure, stale or lost external quote feed, BFF health/probe load, ledger voter roll and ingestor restart; add the 2026-12-17 options chain 503/pricer-outage/stale-underlying drill asserting bounded terminal request fanout, REST/last-good fallback and recovery; assert no silent data loss, bounded logs and clean alerts.

**#63 — BFF and market-data interface parity (P3)**
Remaining optional/deferred slice:

- **#63n (P3; open, partial)** — BFF and market-data enhancement suite: remaining optional slices are WebSocket trading API, OCO/order lists, MMP, portfolio/SPAN margin views (coordinate #46g D19), richer liquidation/ADL/options risk analytics, and full Binance SDK auth/signing (postponed under #37g/#1b), plus 2026-12-17 report protocol backlog: deeper depth defaults, ETag/304 adoption for discovery/chain polling and options-mark history analytics. Source: interface review §5; live-terminal reports.

**#60 — trading-terminal trader review follow-ups (P3 remainder)**
Remaining trader-review work is the enhancement suite below; the 2026-12-17 report backlogs are
folded into #60s and the #64 pieces.

- **#60s landed slice (2026-12-22; #60s stays open, partial)** — Charting: pure
  `lib/indicators.ts` MA(7/25)/EMA(12/26)/BOLL(20,2σ)/VWAP calculations, persisted indicator toggles,
  crosshair/last-bar OHLCV legend, mark/index price lines, fullscreen chart, 30m interval and a
  recent-bars data-table alternative with chart aria description; options: direct contract search
  (`lib/optionsSearch.ts`) and per-underlying favorite strikes (`lib/optionsFavorites.ts`) with a
  persisted favorites-only chain filter; wallet: persisted hide-zero-balances toggle
  (`lib/walletView.ts`) and copy-transfer-ID affordance (`lib/clipboard.ts`).
- **#60s (P3; open, partial)** — review roadmap Phase 3 enhancements plus the 2026-12-17 report backlogs: charting suite (indicators/MA/EMA/BOLL/VWAP, drawings, fullscreen, crosshair, more intervals, mark/index overlay), depth/heatmap and deeper book levels (20+)/grouping presets/visible depth scale/show-more/cumulative labels/sticky mobile ladder, trade analytics and compare, one-click trading/keyboard submit and remembered preference, order-type parity (STP selector, trailing stop, peg, market-to-limit, spot OCO/bracket, perp last-price triggers/STOP_MARKET/TAKE_PROFIT_MARKET, GTD presets; align ticket support with advertised exchangeInfo types), position management (partial/limit close, inline TP/SL edit, per-position margin add/remove, realized PnL column, leverage/margin-mode editing, reduce-only prefill; options partial close/manual exercise when supported), options combo/strategy batch-leg execution, chain-row amend/cancel hover actions, watchlist/favorite strikes, cross-expiry all view, Greeks toggle, payoff/exercise/close-at-expiry hints, recent trades/book-depth aggregation, direct contract search, richer history filters/export, expiry countdown/auto-switch/settled history, wallet valuation/hide-zero/copy IDs/export-import/direct perp↔options route progress/optional deposits-withdrawals, notification per-user/target buckets, browser notification/webhook, MM alert grouping/mute/fill-size threshold/sound coalescing, session/build-reload persistence and Reload notice, chart accessibility alternatives, MM bulk cancel/select/flatten, quote controls (post-only default, bps offset, mass amend, pause quoting) and risk dashboard (net Greeks by expiry/underlying, aggregate margin/free collateral, stress loss), mobile bottom dock/card rows/calls-puts toggle/landscape; fee-tier preview and localization.
The 2026-12-17 report backlog is consolidated into this item.

**#43 — ledger scale and storage (strategic P1; design complete; static two-shard slice landed, storage/migration deferred to P3)**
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

**#18 — capacity and soak assurance (P2)**

- **#18d (postponed — P3 until user management)** — Multi-host, TLS/auth capacity run. Done when one run covers multiple hosts with authentication enabled. Revisit after #1b/#40b.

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

1. **Platform correctness/security and rollout** — #13a feed race, #7b/#7c
   namespace/RBAC/default-deny, #40a ledger service auth and #20a automated incompatible-upgrade
   drill; #1a/#1c/#1d/#1e/#61a remain P0 production gates that cannot be fully verified on one
   host.
2. **Projection and multi-node NATS** — #38a PostgreSQL schema/projector, then #38b–#38e and #39c;
   #40c follows #40a. #8 multi-node NATS is running.
3. **Feed correctness and archive evidence** — #31 archive/trade-ID integrity, #33 Aeron
   publication lifecycle and #17 archive importer/reconciler.
4. **Resilience and observability** — #62g metrics/alerts, #62h fault-injection/soak, #15
   observability integration, then #24 capacity/performance.
5. **Product follow-ups** — #25 pre-trade rules and delivery
   #66c/#66g hardening and mark refinement.
6. **Production-gate track** — non-ranked #1a/#1c/#1d/#1e/#61a (P0), #9/#10 multi-host
   storage/fabric evidence (P1), #12 gateway decision (P2 deferred; P1 when triggered), deferred
   #32/#34/#43c/#43e/#53e, #65 forecast and the postponed user-auth items.

The `P0`–`P5` phases inside the historical-bar design are implementation phases, not this file's
P0 defect priority; #17 is the open P2 historical-bar item here.

## Caveats and deferral decisions

- **Options and delivery priority:** options remains the top product track; the ledger, discovery, pricer,
  BFF/REST, workers, control plane, terminal and worker supervisors are live. Delivery futures V1 is
  live in the OrbStack lab with follow-ups tracked in #66c/#66g. Options-ledger acceptance evidence
  is in `docs/options/OPTIONS_LEDGER_ACCEPTANCE.md`. The expiry/settlement forecast (#65) is a
  planning slate and does not preempt ranked P0/P1 work. Do not start the deferred ledger scale
  storage/migration (#43c/#43e remaining), user management or optional perp-depth work ahead of
  unblocked P0/P1 items. Removed/expired option targets cannot strand orders or holds: the
  dispatcher terminalizes halted or past-cutoff records without an engine write and `options-expiry`
  discovers missing expired contracts from the ledger catalog (2026-12-22 live-safety fix).
- **Live-terminal reviews (#64; 2026-12-17):** open residuals from the three 2026-12-17 live
  terminal reviews are #64n–#64o; #62e covers the pricer/index-feed outage and #62f covers worker reconnect/ledger-roll resilience (both complete in History), with
  observability/fault-injection facets in #62g/#62h. `liquidity-rs` simulator user-ID changes are
  external (#64o); report environment pod rolls/503s are not reproducible product defects.
- **Gateway (#12):** no public gateway is built until a secured public edge (service TLS and,
  when user management exists, user authentication), packaging, a second non-Rust client or
  automated cutover requires it. The design stays in `docs/GATEWAY_ROUTING.md`; user auth is
  postponed.
- **Aeron Raft transport (#30):** not adopted; the gRPC/tonic transport is the only Raft
  transport. `docs/TRANSPORTS.md` is historical.
- **Latency investigation (`docs/DERIBIT_LATENCY_INVESTIGATION.md`):** public-source Deribit/
  Coinbase study; P99.9/P99.99, per-hop breakdowns and engine/replication internals are
  unpublished, so no P999 claim. Deribit figures are exchange-side request–response, not our
  client e2e baseline; bare-metal LD4 colocation, no-TLS private paths, a 10 ms speed bump and a
  5-node in-region Raft topology are product/deployment/security decisions, not default
  performance commitments. Our baselines remain in `docs/PERFORMANCE.md`.
- **Local-lease semantics (Raft edge-case matrix):** idempotency keys cover retries;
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
  Secret/TLS; `#1d`), MDS-I25 (NATS auth/mTLS; `#1d`), MDS-S01 (REST/TDengine redirect
  hardening; `#1c`), MDS-S03/S04 (archive durability/trade-ID bounds; `#31`) and the partial
  MDS-S05 detached transport-source task join.
  Evidence residuals are the live two-writer split-brain drill above, concurrent live gap/revision
  writes, archive importer/reconciler (`#17`) and multi-host transport/TLS (`#10/#1d`);
  MDS-I23 production CRs must set API CIDR/ports and MDS-SQL10 notices can expire if a writer is
  stopped longer than KEEP.
- **Ledger lab (#37):** the lab cell is `LedgerService/ledger-ha`; `ledger-ha.yaml` is the static
  bootstrap fallback and `ledger-ha-lab.yaml` adds OrbStack node/pod access. The ingestor
  initial-`EventsStatus` backoff and `spec.httpWrites` guard are live. `fx-eu-02` is Reserved, so
  the `audusd`/`usdjpy` targets return `503` until that shard starts.
