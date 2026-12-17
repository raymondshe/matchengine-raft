# TODO

Last reviewed: 2026-12-17. Working roadmap only; completed detail lives in the History section and
git history — check out an earlier `TODO.md` from git for the full record
(`git log -- TODO.md`, then `git show <commit>:TODO.md`). Measurements remain in
[`docs/PERFORMANCE.md`](./docs/PERFORMANCE.md). See `AGENTS.md` for commands and the current branch
state.

**Current baseline.** The engine runs OpenRaft 0.10.2 with a segmented WAL, snapshot v11, exact
18-scale `Fixed` values, the full v11 order-type set with STP and asset-aware fees, a replicated
event log, local-lease reads, bounded admission and Aeron/NATS market-data egress. One process or
cluster trades one symbol; multi-symbol isolation is deployment-level. The control plane manages
fifteen `matching.io/v1` CRDs through the API server, with a Lease-elected operator, one-pod-at-a-time
rolls, release/capacity gates, cross-shard migration, scheduled signed backups and a manager GUI
with create/edit/scale/rollback and read-only preview plans for shards, market-data services and the
terminal. Four fast-only market-data services and one global terminal service feed the React
terminal, which the control plane renders from a `TradingTerminal` CR in the production overlay;
the OrbStack quickstart serves the terminal from the static `quick-terminal` Deployment. Options V1 is complete: the
options ledger, #47 dynamic market-data discovery, #48 the off-ledger pricer/risk service, #49a/#49b
the options BFF/Binance-compatible REST surface, #50 the expiry/risk-close workers, #51a–#51c the
options control plane/family discovery/listing lifecycle, #52a–#52c the chain-first terminal and
#54's supervisor family shard plus risk/expiry worker supervisors are landed. The #53a
`LiveContract` read model is landed (one operator-written object per contract, monotonic
revision); #53b (spot/perp feed registration), #53c (group/chain revision), #53d
(settlement/tombstones) and #53f (consumer consistency) are landed, completing the #53 slice
(the optional direct-etcd #53e remains deferred). The options-ledger audit #58 is complete
(#58a–#58h landed); #57's implementation is landed and only its 1M-position
acceptance rerun remains. #50c liquidation penalties are landed (History);
#56 daily options expiry/rotation is complete (History), and multi-book remains deferred. The checked-in quickstart experience profile
runs 146 contracts/4 expiries (three 21-strike daily chains in per-date supervisor shards plus the
20 static contracts) at 146/146 ready with zero engine-child restarts. Generated dates follow
`<target>-<expiry-date>`, for example `quick-options-261214`; the static chain is
`quick-options-261225` with `workloadName: quick-options`, so its catalog name follows the same
convention while adopting the live StatefulSet/PVCs instead of resetting per-contract engine
state. A delisted date past retention has its symbols, CRs and date shard removed automatically. All stateless options workers (expiry, risk, dispatcher,
ingestor and bridge) run as batched children of one `options-worker-supervisor` pod per cell:
one batched expiry child, one batched risk child and three singletons (five children on the
quickstart, independent of chain size). Expiry/risk keep the replicated contract spec cached for
30 s (invalidated on every status write) and a settled contract short-circuits, so the 1 s idle
cadence is a local timer check rather than a ledger read per contract per tick.

All 20 Raft edge cases E01–E20 are implemented; the remaining matrix work is acceptance evidence,
not implementation. The market-data audit blockers MDS-B01–B04, MDS-I01/I02/I18 and
MDS-SQL03/05/08/09 were remediated; later 2026-12-01 batches closed the fence/recovery,
historical-provenance/query, feed-identity/supervision and WebSocket-resource findings detailed in
History, and the 2026-12-03 #19 pass closed the final-value flush, snapshot-copy/lock and
`/klines` catalog hot paths. The 2026-12-04 review of #19 fixed the pipelined-query admission bound
and default-range freshness; its accepted low residuals were then closed under #19a. Remaining
audit findings stay in the active queue. A 4,096-client one-stream exact
fan-out run passed; the 4,096 × 1,024 aggregate is intentionally capped by the 16,384-receiver
budget and remains a #18 capacity item. A 2026-12-01 review of `docs/MARKET_DATA_PLAN.md` against
the code found completeness/evidence gaps: U9's sparse first-fill bars and per-entry depth deltas
shipped (#22, 2026-12-01); multi-instance parity (#23) is complete (History); the Aeron publication
lifecycle (#33) and bar `q`/wire v8 (#34) remain; the plan's version drift was fixed by #21 (History, 2026-12-14).
Authoritative history was
live-validated in the OrbStack lab on TDengine 3.3.6.13 (`history-arm64-v23`): event-time sealing,
durable-gap finality, exact `/klines`/`/bars` values, repair cursors and the `503` outage path pass.
The 2026-12-15 #2 acceptance pass closed the remaining checks: `410`/pre-listing behavior after
shortening `KEEP` from 3650 to 30 days (including TDengine's `KEEP >= 3 * DURATION` constraint and
one-day database creation), duplicate-timestamp replacement versus the monotonic audit allocator,
`REPLICA 3`/`VGROUPS 3` on three dnodes plus a three-mnode K8s HA profile, and UTC `INTERVAL(24h)` on
a non-UTC server.
The lab `match-observability` stack was intentionally scaled to zero to save memory requests; restore
it before relying on Grafana, Prometheus or Loki.

**Ledger baseline (2026-12-02).** A new standalone `ledger/` crate now provides the OpenRaft 0.10
foundation for in-memory asset management: fixed-width `Copy` commands/responses, double-entry
accounts and holds, `FxHashMap` apply with canonical snapshots, direct reuse of the engine's
segmented `LogStore`, gRPC `Submit`/`GetAccount`, unary Raft AppendEntries/Vote/PreVote, chunked
snapshot install, a 3-voter leader-kill test, a late-learner snapshot test and a node binary. The
postcard wire benchmark is 33 B / 17.2 ns encode and 16.5 ns decode for a `Reserve` command versus
98 B / 110.6 ns / 243.2 ns for JSON. The order-intent slice adds `PlaceIntent`, cancel/amend,
bind/reject/expire/confirm, an in-ledger outbox and `SettleFill` with maker/taker fees, idempotent
client keys, fill dedupe and property tests. The ingestion slice adds gRPC `StreamEvents`/JSON
`/events` consumption, a replicated cursor, sequence indexing, atomic `ApplyEngineEvents` and
`SettleBatch`, and block-and-retry on unknown fill sequences/overflowed fields. The enforcement
slice adds the `dispatcher` outbox recovery worker, `ledger-cli` (`deposit`/`seed`/`account`/
`cursor`), `ingestor --start-at-tail` over the selected transport (gRPC
`MatchEngineApi.EventsStatus` by default), DNS-capable `host:port`/`http://` addresses, the
`ledger/docker/k8s.Dockerfile`, and the three-voter `k8s_control_plane/deploy/ledger-ha.yaml`
lab cell plus its `ledger-ha-lab.yaml` node-access overlay. The control plane renders per-target `ledgerAddr`/`ledgerTarget` into `targets.json`,
validates the pair, requires it on every target when `spec.requireLedger` is set and admits
`match-ledger` to the shard gRPC port. The 2026-12-02 OrbStack integration test passed with the
active engine shards, ledger and BFF: exact holds, fills, cancels, balances and cursor across a
ledger restart. The lab runs engine `k8s-nats-arm64-v12`, ledger `arm64-v46` (wire 6), BFF
`arm64-v49`, ledger probe `arm64-v48`, perp ledger `arm64-v23` (three voters), market-data
`history-arm64-v31` (options history `history-arm64-v32`), terminal `arm64-v52`,
options ledger `arm64-v6` and control plane `operator-v158` (risk/expiry run under
`options-worker-supervisor` pods); all six
desk symbols (btcusdt 11, eurusd 12, gbpusd 13, eurgbp 14,
nzdusd 15, eurchf 16) are ledger-enforced on packed/supervisor shards, with the dispatcher
claim/lease, ledger follower reads and engine follower reads/event streams implemented. The
ledger API coalesces concurrent `Submit`s into Raft `Batch` entries (wire 6) and packs up to
eight entries into one WAL append/fsync; lab placement (before this change) measured
220/844/2,795/4,244/6,752 orders/s at C=1/8/32/64/128 in-cluster with every-append fsync, and
8,907/s with two BFF replicas (details in `docs/ORDER_SYSTEM_BENCH.md` and
`docs/QUEUE_OF_QUEUES.md`). The bare-metal 3-voter comparison
(`docs/RAFT_3NODE_COMPARISON.md`) measured 3,556 intents/s at C=64; the
2026-12-05 #41f group-commit change packs up to eight 128-command entries into one
`client_write_many` call, so one WAL append/fsync covers several entries. With
every-append fsync it measured 26.5-27.7k intents/s at C=512 (1.84x the
one-entry control; p50 18.1 vs 33.4 ms) and 34.2k/s at C=1,024, while C=64/256
stayed within the host's ~4% spread. The #41b `SubmitBatch` RPC then removed the
one-command-per-RPC limit: 1..=128 commands ride one RPC and one Raft entry, and
it measured 14.4k intents/s at C=1/batch=128, **155k/s** at C=32/batch=128
(p99 45.9 ms) and 159-161k/s at C=64-128, within 2.2x of the engine's 357k
orders/s. The #41g applied-sequence watch then cut in-process placement p50/p99
from ~41-43/47 to ~17-22/23-27 ms, and the fill p99 from ~62-72 to
~42-46 ms (`docs/spot/LEDGER_PIPELINE_LATENCY.md`). Execution batches a claimed page into one engine `Batch` and one ledger
`Batch`; the lab drain measured ~142 orders/s at `--batch-max 1` and ~3,300-3,700/s at 128 (#41b).
Batch apply journals only the touched entries and rolls them back on failure (#41a). The
current state machine is still in-memory with full-state snapshots; #43 has an accepted design
([`docs/LEDGER_SCALE_DESIGN.md`](./docs/LEDGER_SCALE_DESIGN.md)) but implementation is deferred.
Not yet implemented: a separate
clearing policy service, PostgreSQL
projection/reconciliation, asset registry, scoped service authorization (#40a; user-facing
authorization is postponed), generic batched/streaming RPC and the database-failover drill;
per-target ingestor leases and the HPA are implemented.
Current spot ledger contract: `ledger/README.md`; condensed design record: `docs/spot/IN_MEMORY_ASSET_MANAGEMENT.md`;
historical blueprint: `docs/spot/LEDGER_RAFT_IMPLEMENTATION.md`.
Order-system placement/tuning benchmark: `docs/ORDER_SYSTEM_BENCH.md`.
Bare-metal 3-node ledger-vs-engine Raft comparison: `docs/RAFT_3NODE_COMPARISON.md`.
Perpetual/position-management design record and decision log: `docs/perp/PERPETUAL_DESIGN.md` (#46; current contract:
`perp_ledger/README.md`); D1 is decided (separate perp ledger + bridge), D2 is isolated margin v1, D11 is user-range
sharding and D18 is the durable bridge worker; D1, D2, D4, D6, D8, D11, D18 and D21 are decided across the V1 slices
with #46a policy sign-offs and D19/D3/D5/D7/D9/D10/D12–D17/D20 still tracked by the design gate. #46f is complete.
Options architecture and V1 design: `docs/options/OPTIONS_SYSTEM_DESIGN.md`; the V1 reference
example is **QQQ/USD** (100 shares per contract, USD quote), with crypto/USDT using the same model.
Condensed market/feature survey, design principles, reuse map and decisions O1–O12:
`docs/options/OPTIONS_SYSTEM_SURVEY.md`. Option writing margin/leverage:
`docs/options/OPTIONS_MARGIN_AND_LEVERAGE.md` (stress IM/MM, cash-secured/margin modes, proposed
5×/8× caps, liquidation/backstop and insurance pool). API compatibility:
`docs/options/OPTIONS_BINANCE_API.md` (Binance Options `/eapi/v1`, `/market`/`/public`/`/private`
WebSocket streams, auth/error/rate-limit conventions and native chain/margin extensions). Trading
UI: `docs/options/OPTIONS_TRADING_UI.md` (Binance-referenced chain-first layout, expiry/strike
filters, margin/leverage ticket, payoff and positions/orders/exercise history).

**Options V1 ledger slice (2026-12-09).** The options-native ledger is landed in
`options_ledger/` (separate OpenRaft group, wire/snapshot **v3**): contracts and declarative
bootstrap, USD collateral/holds and the spot bridge, risk policy/checkpoint/mark, premium and
stress-IM reservation, the submit/cancel/amend outbox with replicated leases, the `options-dispatcher`
(sole engine writer), `options-ingestor` ordered fills, `options-bridge` reconciliation with the
`bridge_not_backed` gate, signed positions and margin accounting, margin quotes/account risk and
paged deterministic expiry settlement with insurance/shortfall accounting, plus the
`options-expiry`/`options-risk` phase and risk-close workers. The workers run as one batched
expiry and one batched risk child under one combined `options-worker-supervisor` pod per cell with
the dispatcher, ingestor and bridge (five children on the quickstart and production QQQ reference,
independent of contract count). Each contract keeps the spec cached for 30 s and a settled contract
short-circuits, so the 1 s cadence does not issue one ledger read per contract per tick. The
`options_e2e`, `options_pipeline` (real engine), `options_ha`, `options_bridge`, `workers` and
`status` tests pass. #51a/#51b/#51c (the control plane, family discovery/ready gate and listing
lifecycle) and #52a–#52c (the chain-first terminal, live book/tape, virtualization, margin and
mobile sheet) are complete. #47 dynamic market-data discovery (D0–D4) is complete, #48 the
off-ledger pricer/risk service, #49a/#49b the options BFF/Binance-compatible REST surface and #50
the expiry/risk workers are also complete, and the #49c WebSocket surface (public aliases,
private user-data stream, marks/index/lifecycle/ticker/OI and Greeks/risk) is complete. The #53
billboard read model is landed in #53a–#53d, completing the #53 slice.

**Perpetual baseline (2026-12-06).** The perpetual V1 layer is landed, and options V1 is also
landed ([design](./docs/options/OPTIONS_SYSTEM_DESIGN.md)). The
foundation is implemented in `perp_ledger/` (`matchengine-perp-ledger`, own Raft/wire/snapshot v8):
instruments, USDT collateral accounts/holds, idempotent bridge credit/debit, perp intents/outbox,
ordered `ApplyPerpEvents`, mark checkpoints, snapshots and gRPC. The #46d position/margin core is
landed: isolated position margin moved from order holds, entry/realized/unrealized PnL, partial
close/flip, liquidation price, a long/short per-instrument risk index, bounded idempotent funding
sweeps, insurance-pool registration and incremental open interest. The order-system BFF carries
spot and perpetual targets in one process (`perpLedgerAddr`/`perpInstrument`/`perpTarget`),
reserves perp margin, binds/cancels the engine sequence, and exposes the perp account/positions/
mark/risk in `/demo/api/state`. The control plane renders the perp target fields and validates
`requireLedger` per product. The perp dispatcher and ingestor vertical slice is also landed:
`perp-dispatcher` is the sole engine writer, `perp-ingestor` applies ordered fills, and the BFF
returns durable pending intents by default. The #46e dispatcher/ingestor hardening is landed:
replicated outbox leases, per-target engine-batch coalescing, a multi-target ingestor process, perp
amend, mark-based TP/SL decisions, the D21 sequence→cell router/cross-cell postings, the collateral
bridge worker and 1,000-target claim/bind/cursor evidence. The live mark-trigger worker lands with
the #46c mark service, which is now landed.
Funding, liquidation, insurance and ADL now have a full workflow (#46f), including engine-order
ADL, the bankruptcy-price backstop auction, the 100k drill and a published latency SLO. D4/D6/D8
are recorded at MVP scope, D2 is isolated v1, D20 remains a recommendation and D21 is implemented.

**Working order (2026-12-17, post #63 and terminal/operator follow-ups).** The platform is the base.
Options V1, including the chain-first terminal, 82-contract supervisor family shard and daily-chain
rotation, is live; #53a/#53b/#53f, #54-S3/S4/S5, #57a–#57g and #47 D4 are landed, so only the #57
1M-position acceptance evidence remains on the options track. The round order is:

1. finish the security/rollout gates (#20a, #7b–#7c) and the feed-correctness gate (#13a);
2. land the PostgreSQL projection (#38a) and ledger service auth (#40a), then #38b–#38e/#40c/#39c;
   the multi-node NATS cluster is landed (#8, History);
3. close the #57 1M-position/snapshot acceptance rerun (the last options close-out item);
4. complete the remaining P2 evidence/product-depth queue (#33, #41c, #15, #17, #24–#26, #31,
   #13b, #18c, #46a); #58 options-ledger audit follow-ups, #46g P2 read budgets, #18a/#18b and
   #42 read-offload are complete (History);
5. keep the P0 internal security gates and blocked/multi-host evidence (#1a/#1c/#1d/#1e, #9/#10)
   in the production-gate track, and the postponed user-auth items out of the queue.

The ledger scale implementation (#43c/#43e) and the direct-etcd billboard service (#53e) are
deferred. User-management and user-facing authentication work (#1b, #37g, #40b, #18d) is
postponed until an identity service exists. The full piece backlog is below the table; after each
round, promote the next pieces and re-rank. Parent IDs stay
stable (`#1`, `#45`, ...), piece IDs are `#<parent><letter>`, and a parent closes when every piece
closes.

Priority key: **P0** = known correctness/security defect, do first once its gate infrastructure
exists; **P1** = production safety, correctness and operability; **P2** = evidence/verification,
scale, observability and important non-blocking work; **P3** = later/optional. Postponed
user-management/auth items use P3 sequencing even when their eventual production severity is
P0/P1 (see the postponed section). `Rank` is the current
working order; `Pri` is production severity. A P2 correctness
defect can outrank a P1 production gate that is blocked or already partly validated in the lab.
`Lab` says whether the full item can be reproduced on the single-host OrbStack lab: **yes** =
end-to-end, **partial** = a meaningful subset, **no** = needs a second host, external object
storage/CSI or a blocked benchmark, **n/a** = documentation. The product critical paths are the
strategic exception to the lab-only ranking rule: options is the current top product priority and
the next perp vertical slice follows; decision-gated or partial product pieces may rank above
lab-only platform work when they are on the product's next vertical slice. Within the lab
tier: correctness/data integrity, security, rollout/evidence, performance, then docs/optional.
Within a tier: impact, cheap prevention window, effort. Items marked **blocked** are production
gates: they stay in the queue but do not count as progress in this lab.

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

**Priority review (2026-12-17, post #63 and terminal API/history cleanup).** #47–#52 are complete.
#53a–#53d, #54-S3, #49c and #50c are complete and live.
#47 D4's per-replica quorum, writer-only history ack, atomic discovery snapshot, JetStream KV
registry, generic feed gate and multi-replica restart/lease-failover tests are landed. Options
remains the top product track, but these are P2 because the static catalog and the existing chain
remain a working fallback. #57a–#57g are landed (History); the only #57 residual is
the 1M-position/snapshot acceptance rerun, which is P2 evidence rather than implementation. The
2026-12-14 audit (#58) landed its index/read/snapshot cleanups; the 2026-12-15 follow-ups
completed the P2 slices (#58a–#58f) and the P3 cleanup (#58g/#58h), so #58 is complete; #59 is
complete (History); #53f is complete (History), closing the Billboard consumer-consistency fixes
(registration family, slot, supervisor members, phase/ticket agreement, target-phase refresh,
reserved fields and the terms hash gate). #46g's P2 per-cell read-budget residual is complete
(History); the remaining perp items stay deferred/postponed. The 2026-12-15 trader and technical-operator
reviews ([`docs/TRADING_TERMINAL_REVIEW.md`](./docs/TRADING_TERMINAL_REVIEW.md),
[`docs/CONTROL_PLANE_OPERATOR_REVIEW.md`](./docs/CONTROL_PLANE_OPERATOR_REVIEW.md)) are folded into
#60/#61: both live-trader P0 blockers (#60a TERM-001 spot gate/phase and #60b TERM-002 options
quote freshness) are complete in History; the active queue starts with the existing P1
security/rollout/feed gates, followed by the P1 terminal-state and operator-trust/data-safety
findings, the blocked P1 evidence gates, then P2 product/operator UX and platform work and P3
polish/enhancements. The 2026-12-15 OrbStack health sweep opened #62a–#62h
for runtime resilience: #62a (stalled market-data history, TDengine query exhaustion and dropped
bars) was P0 data integrity and is complete in History (2026-12-16), and #62c (spot ingestion
retry/logging/metrics) is complete in History; #62b/#62d/#62e are P1 operational
hardenings for quarantine recovery, order-BFF health and options pricer/feed resilience, and
#62f–#62h are P2 reconnect/roll, observability and fault-injection evidence. The 2026-12-16 BFF and
market-data interface review opened #63a–#63n for durable `clientOrderId`/order-lifecycle and query/fill-history parity, safe
mass-cancel and batch scoping, unified private user-data streaming, canonical symbol/feed/status
metadata, shared errors and rate-limit contracts, fast market-data/REST parity and conformance
evidence. #63c, #63a, #63b, #63e, #63d, #63g, #63h, #63i, #63f, #63j, #63k, #63l and #63m are complete in History; #63n remains. The former Unsplit
backlog (already round-sized) was folded into this table on 2026-12-15 so every round-sized queue
item has one authoritative rank and priority. P0 internal-security gates (including #61a/OPS-01)
are listed separately because they are only partly reproducible on one host.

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
| 7 | #62b | #62 | P1 | Feed/Correctness | Transient dependency quarantine recovery and readiness consistency | open | yes | Retry/quarantine feed-start failures with backoff and auto-clear when TDengine/feed recovers; make `/ready`, `/discovery/status`, manager symbols and alerts agree on quarantined symbols (`qqq-261216-690-p` stayed quarantined since 09:58Z while still reported ready in one view); regression test transient failure → recovery. Discovery already emits the quarantined list/counters; no retry/auto-clear yet. |
| 8 | #62d | #62 | P1 | Order-System | Order BFF `/health` liveness hang and availability hardening | open | yes | Find/remove the blocking path behind liveness/readiness timeouts that restarted `quick-orders` twice (exit 137, 2,078 connections dropped); make health/readiness cheap and isolated from event-hub/reload work; tune probes and graceful shedding; allow lab HPA/replica headroom where stateless; soak 148 targets/private sockets without probe failure. |
| 9 | #62e | #62 | P1 | Options/Feed | Options pricer and index-feed dependency resilience | partial | yes | Already returns 200 `/health` once any snapshot exists, exposes `source_errors`/`sourceError`/`contract_reloads` metrics and reconnects its NATS publisher. Remaining: startup/no-snapshot liveness still 503, bounded retry/cache/source fallback, contract-reload dedupe, throttle missing-mark worker warnings, and an upstream outage → degrade → recover test. |
| 10 | #61b | #61 | P1 | Ops-Console | Live leader and console-link targeting (OPS-02) | open | yes | Source leader/console pods from CR `status.symbols[].leaderPod/leaderAddr` and deployment/route status instead of `reconcile::simulate`; reserve simulation for explicit demo mode and test console pod matches leader. [`docs/CONTROL_PLANE_OPERATOR_REVIEW.md`](./docs/CONTROL_PLANE_OPERATOR_REVIEW.md) OPS-02. |
| 11 | #61c | #61 | P1 | Ops-Console | Console proxy URL rewrite for template-literal/relative paths (OPS-04) | open | yes | Rewrite backtick/single-quote/relative console URLs or inject the proxy base; add end-to-end proxy tests for spot order search and perp/options lookup across all ledger families. Review OPS-04. |
| 12 | #61d | #61 | P1 | Ops-Console | Reserved supervisor shard rendering and cleanup (OPS-05) | open | yes | Do not render a StatefulSet/pods/PVCs for empty supervisor shards; suppress PVC retention on never-materialized drops; add operator acceptance coverage. Review OPS-05. |
| 13 | #61e | #61 | P1 | Ops-Console | Market-data live-symbol monitor quarantine/counters/subscribers (OPS-06) | partial | yes | API already serves the raw discovery payload (quarantined/counters) and per-symbol subscribers field. Remaining: render quarantine/reason/age/counters/partial errors in GUI, label/exclude pseudo-streams in tradable denominators, populate subscribers, add search/filter/pagination. Review OPS-06. |
| 14 | #61f | #61 | P1 | Ops-Console | Durable complete audit with actor, request, diff and reason (OPS-07) | partial | yes | Request-ID correlation and in-memory audit exist, with coverage gaps (option-ledger create/update/delete/scale/rollback, ledger/perp/order-system mutations). Remaining: append-only durable audit (not etcd) with authenticated actor, operation/approval IDs, before/after diff/reason for every mutation and console action, filtered/paginated API, export/UI; overlaps #1e. Review OPS-07. |
| 15 | #61g | #61 | P1 | Ops-Console | Unified destructive-action guards and confirmations (OPS-09) | partial | yes | Shard drop/upgrade and market-data rollback confirmations exist. Remaining: confirm order-system pause, add dependency/active checks and confirmation for option-ledger delete, gate/remove simulate in CRD mode, replace native prompts with target/diff/typed-confirmation modals and add rollback where supported. Review OPS-09. |
| 16 | #61h | #61 | P1 | Ops-Console | Backup/restore/DR visibility for ledgers and quickstart (OPS-08) | partial | yes | Engine shard backup-status API/tab exists. Remaining: extend backup-status API/UI by kind+name for spot/perp/options ledgers (and other services), surface latest bundle/drill age/stale reasons, wire quickstart or an explicit no-backup warning; overlaps #9. Review OPS-08. |
| 17 | #61i | #61 | P1 | Ops-Console | Live reconcile plan/diff and dynamic symbol count (OPS-03) | open | yes | Feed live pod/leader/config/image/feed/backup observations into plan/dry-run/diff endpoints and UI; keep scenarios clearly secondary and fix dynamic-symbol counts in market-data plan. Review OPS-03. |
| 18 | #9 | — | P1 | Ops | Backup, registry and storage close-out | blocked here | no | Remaining: real object-storage cycle, real registry/digest pull and CSI snapshot drill. Local PVC, `docker save`/`load` and signed CRD drill are in History. |
| 19 | #10 | — | P1 | Evidence | Multi-host fabric and bare-metal evidence | blocked here | no | Remaining: second host, Linux four-voter read/write and lease A/B, real clock drift, Aeron multicast, cgroup v2 isolation and pinned bare-metal workflow. E08 forced fallback is in History. |
| 20 | #57 | #57 | P2 | Options-Evidence | Options 1M-position/snapshot acceptance rerun and acceptance table | open | yes | Implementation #57a–#57g is complete; rerun the published acceptance matrix at 100k/1M positions across 100+ contracts: leader apply/read p99, lock wait, risk sweep time, BFF cold-cache latency, snapshot duration and worker-roll recovery. This is the last options close-out evidence item. |
| 21 | #33 | — | P2 | Functional | Aeron leadership-scoped publication lifecycle | open | yes | Close idle publications on leadership loss; embedded-driver test. Real multi-host fabric remains under #10. Source: `MARKET_DATA_PLAN` U10; 2026-12-01 plan review. |
| 22 | #31 | — | P2 | Func/Sec | Archive/replay durability and trade-ID bounds | open | yes | MDS-S03/S04. Object/PVC retention and checksums, replay through the assembler, archive fsync/rotation semantics and collision-free public trade IDs. |
| 23 | #25 | — | P2 | Functional | Ordered pre-trade rule pipeline | open | yes | Typed first-failure-wins halt/blacklist/notional/flow/cancel-ratio/STP policy outside the stateless desk and matching core. |
| 24 | #17 | — | P2 | Functional | Archive importer, reconciler and gap-gated reads | open | yes | `docs/HISTORICAL_BARS.md` P2: checksummed import, source reconciliation, audited revisions and `409` over known holes. |
| 25 | #62f | #62 | P2 | Ops | Worker reconnect and ledger-roll resilience | open | yes | Improve perp/spot worker and order-BFF leader/endpoint rediscovery and reconnect backoff during rolling updates (transient connection-refused warnings during the 22:51Z perp voter roll; the BFF gRPC channel hung after the ledger pod roll until the pod was restarted because a dead HTTP/2 connection was not detected); add keepalive/timeout reconnect and reduce warning noise; verify no dropped intents/settlements across a roll; investigate why the old perp voter entered backoff/startup failure before replacement. |
| 26 | #26 | — | P2 | Evidence | Raft acceptance evidence and scenario fidelity | open | yes | `docs/RAFT_EDGE_CASE_TEST_MATRIX.md` §6: isolated runs, `--test-threads=4`, ten-repeat P1 runs and recovery p50/p99. Decide whether E02 needs a live partition, E06 a real binary and E20 a process grid. |
| 27 | #62h | #62 | P2 | Evidence | Resilience fault-injection and recovery soak suite | open | yes | Scripted OrbStack drills for TDengine unavailable/memory pressure, stale or lost external quote feed, BFF health/probe load, ledger voter roll and ingestor restart; assert recovery, no silent data loss, bounded logs and clean alerts. Overlaps #18a/#18b. |
| 28 | #62g | #62 | P2 | Observability | Resilience metrics, alerts and manager degradation truth | partial | yes | Prometheus alerts and component metrics already cover bridge/market-data/operator/ledgers/archive/line growth, and pricer/ingestor/options workers expose counters. Remaining: alerts/panels for quarantine age, history lag/dropped events/bar gaps, BFF probe failures/restarts, pricer source errors/index-feed restarts, missing-mark warning throttling and worker reconnect failures; surface degraded components in manager health instead of green counts; restore the scaled-zero observability stack first. Overlaps #15/#61e/#61m. |
| 29 | #15 | — | P2 | Ops/Perf | Observability integration | open | yes | Remaining: Grafana panels/alerts and manager status for queue bytes, encode CPU, close/decode/source-loss/history counters; restore the scaled-zero `match-observability` stack first. Metric emission/Prometheus exposure are in History. |
| 30 | #24 | — | P2 | Performance | CRD scale and soak | open | yes | Thousands of symbols/CRs, status churn, API-server/etcd size, informer memory and workqueue latency. |
| 31 | #61j | #61 | P2 | Ops-Console | Error contract and scoped validation feedback (OPS-11) | partial | yes | Shared `ErrorBody`/`ApiError` now carries `requestId` and `issues` and validation failures use `validation_failed`. Remaining: wrap Axum extractor/query/body/content-type rejections and 404/405 in the same JSON envelope, scope `create_empty_shard` validation to the candidate, and render expandable field-level issues in GUI. Review OPS-11. |
| 32 | #61k | #61 | P2 | Ops-Console | GUI live refresh and deep-link routing (OPS-12) | partial | yes | `marketdata-live`/`marketdata-plan` hash/query deep links and the quickstart terminal fallback link are implemented. Remaining: include options in the live-refresh tick and show the quickstart order-desk front-door hint when no ingress is configured. Review OPS-12. |
| 33 | #61l | #61 | P2 | Ops-Console | GUI list scaling, grouping and data presentation (OPS-13) | open | yes | Server-side paging/filter/search/grouping (contracts by expiry, symbols by state/family), remove the bogus spot-ledger discovery line, surface chain/conditions and avoid whole-table rerenders; add global search palette. Review OPS-13. |
| 34 | #61m | #61 | P2 | Ops-Console | Health, operator lease/watch and validation observability (OPS-14) | open | yes | Readiness covering K8s API/CRD watch/operator lease/heartbeat/last reconcile/backup freshness, expose operator metrics service/links, clickable validation drawer and conditions/observedGeneration/log views. Review OPS-14. |
| 35 | #61n | #61 | P2 | Ops-Console | Manager API concurrency, idempotency and preconditions (OPS-15) | open | yes | Add Idempotency-Key + operation resources/SSE, resourceVersion preconditions, transactional/batched persistence and typed K8s 409/422 mapping; concurrent-operator tests. Review OPS-15. |
| 36 | #61o | #61 | P2 | Ops-Console | Lifecycle completeness for all resource families (OPS-10) | open | yes | Add schema-driven create/edit/scale/plan/delete forms (or guarded YAML/CR diff editor) and missing update/delete endpoints with validation and audit for every service family. Review OPS-10. |
| 37 | #13b | — | P2 | Feed/Evidence | Single-node multi-subscriber behavior | open | yes | Done when two subscribers on one node receive identical frames under load. Source: #13. |
| 38 | #41c | — | P2 | Performance | Ledger zero-copy codec, buffer pool and dedicated runtime | open | yes | Done when measured against the current baseline; bench first and keep the shared ledger-kit wire shape. |
| 39 | #18c | — | P2 | Feed/Evidence | Real NATS/Aeron ingestion under load | open | yes | Done when both transports pass the same fan-out shape. NATS HA cluster (#8) and local soak (#18a) are complete. |
| 40 | #46a | #46 | P2 | Perp-Design | Perpetual design decision sign-off and capacity budget | open | yes | D1/D2/D4/D6/D8/D11/D18/D21 are decided/recorded; sign off remaining D3, D5, D7, D9, D10, D12–D17 and D19–D20 (one-way vs hedge, collateral, linear/inverse, funding, liquidation/insurance/ADL, leverage tiers, reduce-only, routing details, performance target, independent rollout, fees, chart of accounts, portfolio margin, compliance postponed, API scope), publish the capacity budget and version the v1 contract spec. See `docs/perp/PERPETUAL_DESIGN.md`. |
| 41 | #12 | — | P2 | Deferred | Gateway integration | deferred by decision | partial | `docs/GATEWAY_ROUTING.md`: activate only for a secured public edge, a second non-Rust client or automated cutover. Keep keyed retries and typed leader redirects; do not build A/F speculatively. P1 when the public-edge trigger fires. |
| 42 | #29 | — | P3 | Security | Lab-only hardening | open | yes | Root/iptables removal and ingress-nginx Secret scope; keep out of production overlays. |
| 43 | #27 | — | P3 | Performance | Deferred performance experiments | open | yes | F4b/F6/F7/F8 and A4/B3/B4. Bench first; do not repeat the reverted inline fill buffer, arena allocator, or losing bucket/sorted-vector prototypes without a new measured hypothesis. |
| 44 | #28 | — | P3 | Docs | GUI, automation, federation and operator runbooks | open | partial | Remaining order-system forms/actions, migration forms, filters/pagination/diffs/SSE, CLI/OpenAPI/admission surface, multi-cell projection and capacity/DR troubleshooting docs. |
| 45 | #30 | — | P3 | Optional | Engine optional work | open | partial | Remaining: wire negotiation, config exposure, benchmarks/callbacks, transport experiments, backpressure, async-WAL productionization, binary/ITCH/compressed payloads and genuinely required product extensions. |
| 46 | #60s | #60 | P3 | Trading-UI | Terminal enhancement suite: charting, analytics and options combos | open | partial | Review roadmap Phase 3 item 19: indicators/drawings/alerts/multi-layout/compare, depth/heatmap, trade analytics, options combo/strategy execution, saved workspaces/alerts, fee-tier preview and localization. The analysis-only strategy builder and IV smile/wireframe (UI-4) are complete in History. [`docs/TRADING_TERMINAL_REVIEW.md`](./docs/TRADING_TERMINAL_REVIEW.md) §5. |
| 47 | #63n | #63 | P3 | Optional | BFF and market-data enhancement suite | open | partial | Landed lab slice: all-market `!miniTicker@arr`/`!ticker@arr` arrays, configured wider kline intervals advertised/accepted on WS, and read-only `/fapi/v1/positionRisk` with liquidation/ADL fields. Remaining optional slices: WebSocket trading API, OCO/order lists, MMP, portfolio/SPAN margin views (coordinate #46a D19), richer options risk analytics and full Binance SDK auth/signing (postponed under #37g/#1b). Source: interface review §5. |
| 48 | #61p | #61 | P3 | Ops-Console | Console proxy depth: /ready, metrics summary, pod selection, durable action history (OPS-16) | open | yes | Expose selected read-only `/ready`/metrics summaries through the proxy, persist/ship console action logs, allow pod selection per process and tighten per-kind whitelists. Review OPS-16. |
| 49 | #61q | #61 | P3 | Ops-Console | Control-plane accessibility, focus and dialog semantics (OPS-17) | open | yes | Role=dialog/aria-modal/focus trap+restore for modals, fix nav aria semantics, replace native prompts, add reduced-motion support, wrap tables and improve small-screen behavior. Review OPS-17. |
| 50 | #61r | #61 | P3 | Ops-Console | Operator workflow enhancements (OPS-18) | open | yes | Cell overview/health wall, global search/filter, bulk guarded actions with per-item results, audit page/export, change history/rollback, config diff, secret-reference preflight and SSE live updates. Review OPS-18. |
| 51 | #34 | — | P3 | Deferred | Bar quote volume and wire v8 (U9 residual) | deferred by decision | yes | `BarRecord` has no `quote_volume`; the service derives kline `q` from trades. The wire is already v7, so adding `q` is a v8 break requiring a coordinated engine/service rollout. Revisit when a native consumer needs `q` or at the next wire break. Source: `MARKET_DATA_PLAN` U9; 2026-12-01 plan review. |
| 52 | #32 | — | P3 | Optional | Optional Aeron profiles | blocked on benchmark | no | Only if NATS misses the latency target and multi-node CNI/VPC tests pass. |

The table is **0 P0 (lab-ranked), 19 P1 (17 active/partial, 2 blocked here), 22 P2 (21
active/partial, 1 deferred by decision) and 11 P3** items. Both 2026-12-15 live-trader P0 blockers
(TERM-001 #60a and TERM-002 #60b), the #60c–#60r trader follow-ups, #62a, #62c,
#63a–#63m and the #42 leader-read-offload close-out are complete in History; #61e/#61f/#61g/#61h/
#61j/#61k and #62e/#62g are partially landed and their notes list only the remaining work. Ranks
1–6 are the active security/rollout/feed-correctness and projection/auth gates; ranks 7–9 are the
P1 resilience follow-ups (#62b/#62d/#62e); ranks 10–17 are the P1 operator-trust/data-safety
review follow-ups (#61b–#61i); ranks 18–19 are the blocked P1 production-evidence gates
(#9/#10). Rank 20 is the last options close-out evidence item (#57); ranks 21–40 are the P2
correctness, product-depth, resilience, evidence, performance and operator-UX track, with
trigger-gated #12 last in P2; ranks 41–52 are P3 security, polish, enhancement, deferred and
optional work. Completed #53a–#53d, #53f, #54-S3/S4/S5, #49c, #50c, #57a–#57g, #58, #13c,
#13d, #18a, #18b, #59, #60a, #60b, #60c–#60r (except #60s partial), #62a, #62c, #2, UI-4,
#42, #63a–#63m and the #46g P2 read-budget residual were moved to History on 2026-12-12/16/17.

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

### Round-sized work breakdown

Large parents are split into pieces that can close in one working round. The ranked table remains
the portfolio and priority view; these pieces are the execution units, and a parent closes when
every piece closes. Completed parent pieces (#45, #47, #48–#51, #52a–#52c, #55) are in History; the #37c
live 202-handoff/zero-sum probe is also in History. Pieces
whose completion needs
evidence the single-host lab cannot fully produce are production gates even though they remain
listed here as execution units. Items left whole are single investigations/verifications or P3
optional umbrellas.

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
The perp V1 program and #46g P2 product-depth residual (per-cell read budgets) are landed
(History); the remaining #46 work is the design gate #46a, user-range routing (deferred with
#43e), D19 portfolio margin (P3) and compliance/KYC residuals (postponed with user management).
#46c's external-oracle evidence remains lab-limited.
- **#46a (P2; open, design; D1, D2, D4, D6, D8, D11, D18 and D21 decided/recorded)** — D1 is settled: separate perp ledger + bridge. D2 is settled: isolated margin v1; cross/portfolio margin is a later phase tracked with D19. D4, D6 and D8 are recorded at MVP scope (mark, funding, liquidation/insurance/ADL). D11 is settled: user-range sharding aligned with the spot/order-system shards, engine per symbol. D21 is settled: one cell v1 with the sequence→cell router and cross-cell postings for sharding (implemented). D18 is settled: an idempotent bridge worker with a durable transfer table in the perp ledger and the existing spot `Deposit`/`Withdraw` primitives (implemented). Sign off the remaining [`PERPETUAL_DESIGN.md`](./docs/perp/PERPETUAL_DESIGN.md) decisions D3–D10, D12–D17 and D19–D20: one-way vs hedge, collateral, linear/inverse, oracle/mark and mark transport/WAL budget (D20), funding, liquidation/insurance/ADL, leverage tiers, reduce-only, perp shard routing details, performance target, independent wire/snapshot rollout, fees, chart of accounts, cross-product margin, compliance (postponed with user management) and API scope. The scale audit for thousands of symbols and ~1M positions is [`docs/perp/PERPETUAL_SCALE_AUDIT.md`](./docs/perp/PERPETUAL_SCALE_AUDIT.md); the competitive review is [`docs/perp/PERPETUAL_INDUSTRY_NOTES.md`](./docs/perp/PERPETUAL_INDUSTRY_NOTES.md), and its practices (three-reference mark, price bands, grouped insurance, incremental liquidation, portfolio-margin gap) are folded into the design. Done when the decisions are recorded, the capacity budget is published, and the v1 contract spec is versioned.
- **Later margin phases (P3; deferred)** — D2 is isolated v1. Cross margin and portfolio margin (D19)
  are deliberately deferred; revisit after the isolated perp market, bridge and liquidation path
  are proven. Do not add cross-margin fields to the v1 wire/snapshot.

- **Cross-margin and dynamic curves (P3; deferred later policy)** — #46f's engine-order ADL,
  bankruptcy-price backstop auction, 100k drill and latency SLO are complete
  (History). Cross-margin/portfolio shortfall, socialized-loss governance and
  dynamic premium/interest curves remain later policy slices; do not add them to
  the v1 wire/snapshot. See
  [`docs/perp/LIQUIDATION_AND_FUNDING.md`](./docs/perp/LIQUIDATION_AND_FUNDING.md).
- **#46g (P2 residual complete — History; D19/routing/compliance deferred)** — The leader-aware
  `PerpLedgerClient`, the three-voter `perp_ha` test, the cross-cell router leader-kill test,
  per-cell liquidation budgets, the live OrbStack three-voter cell with
  `AddLearner`/`ChangeMembership` and a graceful leader kill, and the P2 per-cell read budgets are
  landed (History). The read budget admits every perp read RPC against request, weighted-unit and
  per-second limits, returns `RESOURCE_EXHAUSTED` + `retry-after-ms`, maps to BFF `429
  perp_read_budget`, exports `perp_read_budget_*`, renders via `PerpLedgerService.spec.readBudget`
  and pages via derived indexes. The portfolio-margin gap (D19) is the P3 later policy slice;
  user-range shard routing (D11) is deferred with #43e, and compliance is postponed with user
  management. The spot ledger remains independently rollable.

**Options V1 vertical slices (completed #47–#51 and #52a–#52c, plus #55 and #56, are in History)**
The ledger, discovery, BFF, control plane, workers and terminal are landed. The only active
options close-out item is the #57 1M-position acceptance rerun; #58 (#58a–#58h), #53a/#53b, #53f,
#56 daily expiry/rotation, #49c, #50c, #54-S3, #57a–#57g and UI-4 are complete (History).
The design, API, margin and UI documents are in [`docs/options/`](./docs/options/README.md).

**#49 — options WebSocket streams (complete; 5k-connection lab soak — 2026-12-11)**
The completed #49a (options target/native reads), #49b (`/eapi/v1` REST) and #49c (public/private
WebSocket streams) entries are in History.

- **#49c (P2; complete)** — Binance WebSocket streams. Design:
  [`OPTIONS_WEBSOCKETS.md`](./docs/options/OPTIONS_WEBSOCKETS.md). **Impact:** no new pod, CRD,
  controller or database. **Implemented:** market-data `/market/stream` and `/public/stream`
  (bare control or `?streams=` combined), with `optionTrade`/`optionBookTicker`/`optionDepth…`
  aliases normalized onto the engine feed while the combined wrapper preserves the subscribed
  spelling; options-ledger `StreamUserEvents` (ordered per-user order/fill/risk/transfer events
  derived from the apply loop) and `GetUserOverview` (one atomic all-contract user read); BFF
  `OptionsWsHub`, a 60-minute process-local `ListenKeyStore` shared by `/eapi/v1/listenKey` and
  the native `/options/v1/private/listen-key` routes, `/private/stream` plus `/ws/<listenKey>`,
  and the `SNAPSHOT`/`ORDER_TRADE_UPDATE`/`ACCOUNT_UPDATE`/`BALANCE_POSITION_UPDATE` projector;
  terminal `useOptionsPrivateStream` with the existing 1 s polls as reconnect fallback; nginx
  `/private/stream` upgrade route. A ledger resync closes local sockets with `1012`; a slow
  socket is dropped without blocking the feed. **49c-3 mark/index:** `MarketDataService.spec.
  optionsMark` (`underlying`, `underlyingId`, `pricerUrl`, `natsSubject`, `pollMs`) starts an
  options mark source; the pricer `MarkView` carries each contract's public `symbol`, and
  market-data maps it to the discovered runtime, merges the live BBO and publishes
  `<underlying>@optionMarkPrice` (one frame per contract, latest value, `h:false` when stale) and
  `!index@arr`. **49c-3 lifecycle and 49c-4:** `!optionSymbol` publishes the time-derived
  `listed`/`trading`/`close_only`/`expired` phase from the registration's additive `phase`;
  `optionTicker` maintains a per-symbol 24 h rolling trade window; `optionOpenInterest` polls the
  BFF `/eapi/v1/openInterest` once per minute and publishes per-expiry rows; the private BFF emits
  aggregate `GREEK_UPDATE` for held contracts and transition-only `RISK_LEVEL_CHANGE` from
  `GetUserOverview.risk`. **HA:** listen keys now use a shared NATS JetStream KV bucket
  (`max_age` 60 min) with a process-local fallback, cross-replica `revoked` notifications, a
  per-replica 8,192-connection admission cap and the existing bounded queue/drop behavior.
  **49c-5 evidence:** a graceful options-ledger restart closed the private socket with `1012`
  (`ledger resync`), the client reconnected and a new order pushed `ORDER_TRADE_UPDATE`; a BFF
  replica restart kept the NATS-KV key valid; a 5,000-connection burst produced 5,000 `SNAPSHOT`
  frames with zero errors in 9.9 s; cross-replica `DELETE` closed the socket on the other replica.
  A 10k-connection capacity run and terminal adoption of the public mark stream are optional
  capacity/UI follow-ups, not protocol gaps. Done when a reconnect resyncs exactly and no new
  workload appears; order/amend/cancel, GREEK/RISK, mark/index, ticker, OI and `!optionSymbol`
  are verified live.

**#50 — options liquidation penalty (complete #50c — History)**
Design: [`OPTIONS_MARGIN_AND_LEVERAGE.md`](./docs/options/OPTIONS_MARGIN_AND_LEVERAGE.md) and
[`OPTIONS_SYSTEM_DESIGN.md`](./docs/options/OPTIONS_SYSTEM_DESIGN.md) §2.5–2.6. Completed #50a
(`options-expiry`), #50b (`options-risk`) and #50c (penalty, wire/snapshot v3) are in History.

**#53 — live contract billboard (P1; B1–B4 and #53f complete, B5 deferred — 2026-12-15)**
Design: [`docs/CONTRACT_BILLBOARD.md`](./docs/CONTRACT_BILLBOARD.md). etcd is already the
control-plane store through the Kubernetes API server, and options already create one
`MarketDataRegistration` per contract and per active spot/perp deployment (#53b); the live-contract facts
are federated across `TradingSymbol`/`SymbolDeployment`/`SymbolRoute`, the ledger service CRs,
`OptionUnderlying`/`OptionExpiry`/`OptionSeries`/`OptionsRiskPolicy`, `MarketDataRegistration`,
`OrderSystem` targets and each product's status. The proposed `LiveContract` read-model CRD (one
object per contract, operator-written) projects immutable terms, engine, feed, ledger, risk,
grouping/chain revision, phase and the immutable settlement block. The projection is the
operator-written read model; runtime consumers use the rendered target files and
`MarketDataRegistration` rather than watching `LiveContract` directly. No product service opens
an etcd client; the direct-etcd alternative is a dedicated billboard service only for
non-Kubernetes deployments. The current registration map is in
[`docs/ETCD_STORAGE.md`](./docs/ETCD_STORAGE.md); discovery is in
[`docs/MARKET_DATA_DISCOVERY.md`](./docs/MARKET_DATA_DISCOVERY.md).
- **#53a (P1; complete 2026-12-12, History)** — Operator-written `LiveContract` read-model CRD,
  one object per contract, with the canonical terms/engine/feed/ledger/grouping/phase fields and a
  monotonic per-contract revision. The operator projects spot, perpetual and option contracts and
  writes only changed documents. S3 added `chain_revision`/`family_shard` and the dynamic target
  catalog; settlement/tombstones are the #53d slice (complete 2026-12-14).
- **#53b (P1; complete 2026-12-13, History)** — The operator renders one `MarketDataRegistration`
  per active spot/perpetual deployment; the registration, engine publisher and `LiveContract.feed`
  share `k8s_control_plane/src/feed.rs`. A discovery-enabled service renders no static
  `--symbol`/feed args, so a new spot/perp symbol needs no feed rollout; a discovered perp mark
  source waits for its symbol runtime.
- **#53c (P2; complete 2026-12-14, History)** — Group/chain revision and phase projection.
  `LiveContract.status.group` carries the family phase, close-only flag, per-family chain revision
  and contract/ready counts; `OptionChainExpiry.revision` increments only when that family changes.
  The reloadable target files carry a `groups` array, per-target phase/revision/group, and the BFF,
  terminal, market-data discovery and dispatcher/ingestor consume them. A registration may
  re-announce mutable `phase`/`chain_revision` without a retire, so close-only/settling reaches
  `!optionSymbol`, `/discovery/status` and `/info`; the terminal shows the phase and blocks new risk.
- **#53d (P2; complete 2026-12-14, History)** — Immutable settlement block, close-only/settling
  gates, tombstones and watch re-list/revision recovery. `LiveContract.status.settlement` is
  projected from the options ledger's immutable `ExpirySettlement` (price, timestamp, epoch,
  sources, quorum and ledger sequence); a conflicting replay keeps the first record. Close-only/
  settling now also gates risk-increasing amends in the ledger and non-reduce-only placements at
  the BFF. Delisted contracts carry a `status.tombstone` with a retention window; orphaned read
  models are tombstoned and later deleted without touching ledger history. Market data ignores a
  stale phase/chain revision, and the BFF/dispatcher/ingestor reject a reverted `catalogRevision`.
- **#53e (P3; deferred)** — Optional direct-etcd billboard service for non-Kubernetes
  deployments; no product component gets an etcd client.
- **#53f (P2; complete 2026-12-15, History)** — Billboard consumer-consistency fixes:
  expiry-scoped option registration family, deployment slot in `spot_feed`, real supervisor
  `engineMembers` in BFF targets, one BFF/terminal risk-phase set with the compact
  `GET /demo/api/target-phases` refresh, explicit reserved-field documentation, and
  `contract_hash` as the projection's terms-change gate.

**#54 — options supervisor family shard (P1; S1–S5 complete for QQQ — 2026-12-14)**
Design: [`OPTIONS_SYSTEM_DESIGN.md`](./docs/options/OPTIONS_SYSTEM_DESIGN.md) §2.2,
[`OPTIONS_ENGINE_GROUPING.md`](./docs/options/OPTIONS_ENGINE_GROUPING.md) and
[`CONTRACT_BILLBOARD.md`](./docs/CONTRACT_BILLBOARD.md) §7.4. The revised target reuses the
existing spot supervisor mode, not a multi-book engine: one `SymbolShard` with
`packing.mode: supervisor` and **3 pods** hosts one single-symbol engine process per option
contract per pod; every contract's Raft group has one voter on each pod (3 voters). Each contract keeps its own `TradingSymbol`/
`SymbolDeployment`/`SymbolRoute`, unique slot/HTTP port/`raftIdOffset` range, data directory,
feed registration, ledger contract and `LiveContract` record. `processes.json` adds/removes a
child without a pod-template change; other contracts keep their PIDs and listeners. The BFF,
`options-dispatcher` and `options-ingestor` use a per-contract three-member engine set and follow
the leader; a per-contract leader Service is avoided, and a `LiveContract`-driven target catalog
hot-adds each contract so a new strike does not restart those processes. `maxProcessesPerPod` is 20 in the conservative production profile and 100 for the
lab full-chain profile (validator ceiling 128). The live QQQ `qqq-261225` chain runs all 82
contracts (400..800, 10-point strikes, calls and puts) in one 3-pod shard with 82 child processes
per pod. Risk, expiry and the dispatcher/ingestor/bridge run as children of one combined
`options-worker-supervisor` pod per cell (one batched expiry child, one batched risk child and
three singletons; five children for the production reference and the quickstart lab), so the chain
uses one worker pod and the worker count does not grow with the chain.
A larger chain splits by expiry/strike
bucket above the measured cap. One pod loss removes one voter from every hosted contract but leaves
quorum 2/3; upgrades roll one pod at a time. **S1/S2 and the worker supervisors are implemented and
live:** the control plane accepts a packed supervisor shard, renders per-contract slot Services,
the supervisor `processes.json` and the risk/expiry worker ConfigMaps/Deployments, and the options
ledger/BFF use per-contract three-member sets; `deploy/options-qqq.yaml` is the supervisor
full-chain reference. **S3 is landed (2026-12-12):** the reloadable target files carry a LiveContract-derived
`catalogRevision` plus per-target phase/chain revision, and the BFF/dispatcher/ingestor hot-add a
contract by content hash without a rollout. **S4 is landed (2026-12-14):** the live quickstart
family shard passed readiness, contract add, remove/drain and one-pod replacement drills; see the
History entry and `scripts/options-supervisor-drills.sh`. **S5 is landed (2026-12-14):** a live
multi-expiry rotation, invalid-rotation fail-closed drill and rollback passed with zero restarts;
see `scripts/options-expiry-rotation-drills.sh`. A
multi-book engine group is the deferred alternative if the live contract count outgrows process
packing; the trigger and E1–E6 are in the grouping note.

**#57 — options ledger performance and scale (implementation complete; P2 acceptance evidence — 2026-12-13)**
The consolidated findings are in [`docs/options/OPTIONS_LEDGER_REVIEW.md`](./docs/options/OPTIONS_LEDGER_REVIEW.md).
**#57a (done 2026-12-12, History)** added the `(contract,user)` index,
`positions_by_contract:<contract>:<start_user>:<limit>` and made the risk worker page only its own
contract. **#57b (done 2026-12-12, History)** replaced the `contract_risk(s)` position scans with
a derived per-contract OI/count counter maintained on every position change. **#57c (done
2026-12-12, History)** added follower-preferred postcard reads with the `min_seq` barrier, leader
fallback and a JSON mixed-version fallback. **#57d (done 2026-12-12, History)** resolves an
option symbol from the target catalog terms with no per-backend contract probe. All slices **#57a–#57g are landed (History)**; the 1M-position/snapshot rerun and the
acceptance table remain P2 evidence. **#57e** replaced the process-per-contract workers
with one batched risk and one batched expiry process per cell and bounded supervisor rollouts;
**#57f** made the state copy-on-write for O(1) snapshot clones and moved the history/console pages
onto derived indexes; **#57g** replaced the quadratic `LiveContract` annotation with one
`(contract, target)` index per render. Acceptance checks: 100k/1M positions with 100+ contracts,
leader apply/read
p99, lock wait, risk sweep time, BFF cold-cache latency, snapshot duration and worker-roll recovery.

**#58 — options ledger audit follow-ups (complete 2026-12-15; P2 #58a–#58f and P3 #58g–#58h landed)**
The audit, the verified landed table and the remaining backlog are in
[`docs/options/OPTIONS_LEDGER_AUDIT.md`](./docs/options/OPTIONS_LEDGER_AUDIT.md); the earlier scale
review remains [`docs/options/OPTIONS_LEDGER_REVIEW.md`](./docs/options/OPTIONS_LEDGER_REVIEW.md).
The audit found the right foundations already in place (copy-on-write snapshots, per-user and
per-contract position indexes, per-user order history, pending-outbox indexes, incremental open
interest). The pass removed the full-state work that bypassed them: `margin_quote` computes under
the state lock instead of cloning the ledger; `account_risk_requirements` uses the direct
`(user, contract)` position; sell caps, `user_overview` and the position views use their indexes;
`positions_page` starts at the cursor and `positions_by_contract` resolves the spec/mark once per
page; targeted outbox claims lazily merge per-target indexes with a `BinaryHeap` and stop at
`limit`; `response_records` performs direct outbox lookups; settlement pages `contract_positions`
and emits risk events inline; snapshot load rebuilds derived indexes once and install moves the
`Arc` body; terminal-order retention uses a membership set and exact outbox-index removal;
`has_open_orders` runs only for `Settled`/`Delisted`; the dispatcher caches the contract spec per
claimed page; the risk worker short-circuits terminal contracts; quote and account risk share one
`stress_margin_terms` formula; and the discarded fill `buyer_paid` work is gone. Regression tests
cover cursor paging and merged targeted outbox claims. `cargo fmt`, Clippy and the full test suite
pass.
Landed 2026-12-15:
- **#58a (P2)** — derived per-contract all/open order indexes and a per-user open-order index;
  `orders_by_contract`, `orders_for_user(open_only)` and `has_open_orders` no longer scan retained
  history, with maintenance across bind/confirm/fill/terminal/prune and load rebuild.
- **#58b (P2)** — `amend_intent` uses the shared entry gates and quote path (target-close,
  bridge, last-trade, checkpoint, account close-only, OI/short/position caps and reduce-only
  reservation excluding the amended order); existing short notional uses `max(S,K)`.
- **#58c (P2)** — additive `GetOrders` RPC (one state lock) with a bounded-concurrency fallback for
  older voters; the dispatcher batches order reads for a claimed page and prefetches contract
  specs with 16-way bounded concurrency.
- **#58d (P2)** — bounded background `ArchiveSink` writer thread (256-batch queue, coalesced writes,
  `sync_data` per drained batch, explicit overflow warning, drain/join on drop); terminal-order cap
  pruning archives the removed order too.
- **#58e (P2)** — incremental bridge complete/failed counters and per-asset user-collateral
  liability accumulator replace the metric/liability scans; failure remains idempotent.
- **#58f (P2)** — real snapshot/apply overlap test applies a Raft entry while the encode holds the
  Arc and asserts `cow_clones == 1`; exact-boundary tests cover terminal orders, contracts and
  settlement records.
Completed P3 cleanup 2026-12-15:
- **#58g (P3)** — `positions_page` and `positions_by_contract` now return `OptionPositionPage`
  with page-level `contracts` and `marks` maps plus flat `positions` rows, avoiding one full
  contract-spec clone per row; the risk worker, client, status console and tests were migrated.
- **#58h (P3)** — removed unused `OptionPositionRisk`, `api.rs` decode helpers,
  `dispatch::target_map`, `ingest::parse_target` and the unused worker `liveRevision` target field;
  serialized fields (`OptionEvent.notional`, `PendingAmend.previous_*`/`delta_hold`) stay.

**#59 — terminal private push and bandwidth (complete 2026-12-15)**
The terminal's private sockets are the dominant per-client traffic and backend load. At thousands
of clients, a per-socket poll or a full snapshot after each event multiplies both. The first slice
removes the unnecessary duplication:
- **Catalog once.** The React terminal discovers products from the Binance-shaped
  `/api/v3/exchangeInfo`, `/fapi/v1/exchangeInfo` and `/eapi/v1/exchangeInfo` (falling back to
  `/demo/api/backends` on an older BFF). `/demo/api/state` takes `include_backends=false`, so the
  state read no longer carries the ~100 KB target catalog on a 146-contract chain.
- **Shared asset poller.** `/demo/api/private/assets` and the asset half of
  `/demo/api/private/stream` subscribe to one `AssetHub` poll per `(target,user)`. N idle tabs
  for one account cost one ledger read per second, not N; only changed `AssetsState` frames are
  fanned out and the last frame is sent immediately on connect.
- **Shared match-event watcher.** One `EventHub` watcher per target runs the engine `/events`
  long-poll; all desk sockets receive its pages. A bounded 4,096-event ring backfills a reconnect
  cursor, and an out-of-range cursor resyncs rather than replaying. N sockets no longer mean N
  engine long-polls.
- **No desk state poll.** The React terminal reads `/demo/api/state` only on mount/target change,
  after its own writes and on a private-socket reconnect; there is no periodic reconcile, no
  disconnected fallback timer and no per-event snapshot read. Book/BBO/trades/kline come from the
  public `/md/ws`; orders/fills and balances come from the private `/demo/api/private/stream`
  normalized patches. There is no custom `state` push frame: `/demo/api/state` is the bounded
  initialization/reconciliation snapshot.
- **Changed-section options push.** `/private/stream` sends a full `SNAPSHOT` once on
  connect/resync, then `OVERVIEW_PATCH` with only changed account/risk/position/order/transfer/
  settlement sections and removed ids. The terminal applies the patch locally, so a fill or cancel
  does not resend 200 orders. The duplicate `BALANCE_POSITION_UPDATE` is gone; `ACCOUNT_UPDATE.P`
  carries only the contracts touched by the batch. The old 2 s full-snapshot task is removed.
- **Cross-tab lease guard.** A future-dated localStorage claim (clock jump) no longer strands every
  other tab as "terminal is live in another tab"; a claim more than 6 s ahead is ignored.
Completed 2026-12-15 (details and payload ceilings in
[`docs/PERFORMANCE.md`](./docs/PERFORMANCE.md#terminal-private-push-payloads-2026-12-14)):
- **#59a** — shared `PrivateSocketLimiter` for desk and options private sockets (global 8,192,
  per-user 16; `--private-ws-max-connections{,-per-user}`), with explicit `429`/`503` admission
  rejections and close `1013` for slow consumers. The lease releases when the socket task exits.
- **#59b** — adaptive `AssetHub` cadence 1 s → 2 s → 4 s → 5 s while idle, reset on change and an
  immediate refresh on match events for the target; `/metrics` exposes polls/s, changed-frame ratio,
  subscriber/watcher counts and admission/rejection counters.
- **#59c** — `/demo/api/private/events` now uses the same shared `EventHub` as
  `/demo/api/private/stream`. Fresh subscribers start at the retained tail without replaying;
  burst pages advance by `next_after`; retention loss resyncs with reason `trimmed`. Tests fan one
  page to 1,000 sockets with one in-flight watcher, verify burst/no-loss/no-duplicate plus ring
  backfill, and prove 1,000 asset sockets share one poll per account.
- **#59d** — the options private `SNAPSHOT` carries a 50-order recent window (was 200); the
  terminal loads older history lazily from `GET /options/v1/orders` on the history tab. A unit
  test enforces the documented **4,096-byte** ceiling for a single-order/account `OVERVIEW_PATCH`
  (lab measurements remain 1,346–1,383 bytes).
- **#59e** — `OptionLedgerClient` adds `user_state_after`/`orders_after`; the options private
  projector reads per-contract `GetUserState` + batched `GetOrders` for only the changed orders
  and merges them into the cached overview, falling back to `user_overview_after` only when a
  targeted read fails (gap/reconnect).
- **#59f** — the desk `EventHub` emits Binance-shaped `executionReport` (spot) and
  `ORDER_TRADE_UPDATE` + `ACCOUNT_UPDATE` (perp) frames per subscribed user before the raw event
  page. Terminal `patchDeskStateOrder` patches/removes open orders from fills, cancels, amends and
  new rests, and `ACCOUNT_UPDATE` patches perp positions/balance; writes and reconnects keep
  `/demo/api/state` as the initialization/reconcile read, with no periodic state poll. Perp
  terminal orders stay resolvable for
  the projector through `binding:<target>:<sequence>` in the retained router binding log.

**#60 — trading-terminal trader review follow-ups (P0/P1/P2/P3; [`docs/TRADING_TERMINAL_REVIEW.md`](./docs/TRADING_TERMINAL_REVIEW.md))**
The live trader QA review exercised Spot, Perp, Options, Wallet, deep links and global UX and
filed `TERM-001`–`TERM-305`; every finding maps to a piece below. #60a/#60b and #60c–#60r are
complete in History (2026-12-17).
- **#60s (P3; open, partial)** — review roadmap Phase 3 enhancements: charting suite, depth/heatmap, trade analytics, options combo/strategy execution, saved workspaces/alerts, fee-tier preview and localization; the analysis-only strategy builder and IV smile/wireframe (UI-4) are complete in History.

**#61 — control-plane operator review follow-ups (P0/P1/P2/P3; [`docs/CONTROL_PLANE_OPERATOR_REVIEW.md`](./docs/CONTROL_PLANE_OPERATOR_REVIEW.md))**
The technical-operator review exercised the manager GUI/API, embedded consoles, manifests/plans,
backup/health and guarded actions and filed `OPS-01`–`OPS-18`; each finding maps to a piece below.
The review made no code changes and cleaned up its temporary shard/PVCs.
- **#61a (P0; open, overlaps #1a/#1c/#1d/#1e; production gate not lab-ranked)** — OPS-01: OIDC+PKCE/RBAC/TLS, session+CSRF, internal-only listener and authenticated actor attribution for manager and console actions.
- **#61b (P1; open)** — OPS-02: derive leaders/console pods from CR status instead of simulated observation; clear actual-vs-simulated labeling and tests.
- **#61c (P1; open)** — OPS-04: rewrite template-literal/relative console URLs through the manager proxy and test every console endpoint across spot/perp/options.
- **#61d (P1; open)** — OPS-05: do not materialize workloads/PVCs for empty supervisor shards; skip retention on never-materialized drops; operator acceptance test.
- **#61e (P1; partial)** — OPS-06: API serves the raw discovery payload (quarantined/counters) and per-symbol subscribers field; remaining are GUI quarantine/reason/counter/partial-error rendering, pseudo-stream labeling/denominators, subscriber population and search/filter/paging.
- **#61f (P1; partial)** — OPS-07: request-ID-tagged in-memory audit exists with coverage gaps; remaining are append-only durable audit, authenticated actor/operation/approval IDs, before/after diff/reason for every mutation and console action, filtered/paginated API, export/UI; overlaps #1e.
- **#61g (P1; partial)** — OPS-09: shard drop/upgrade and market-data rollback confirmations exist; remaining are pause/option-ledger-delete guards, CRD-mode simulate gating, unified target/diff/typed-confirm dialogs, accessible upgrade pickers and rollback where supported.
- **#61h (P1; partial)** — OPS-08: engine shard backup status/tab exists; remaining are backup/DR status by kind+name for ledgers/perp/options and other services, quickstart backup warning; overlaps #9.
- **#61i (P1; open)** — OPS-03: live observation-backed plan/diff/dry-run, secondary scenarios and dynamic market-data symbol counts.
- **#61j (P2; partial)** — OPS-11: shared `ErrorBody`/`ApiError` with requestId/issues and validation_failed exists; remaining are JSON envelopes for Axum extractor/query/body/405 paths, scoped candidate validation and GUI field-level feedback.
- **#61k (P2; partial)** — OPS-12: `marketdata-live`/`marketdata-plan` deep links and the quickstart terminal fallback link are landed; remaining are the options live-refresh branch and an order-desk quickstart front-door hint.
- **#61l (P2; open)** — OPS-13: paged/filterable/grouped lists, remove bogus spot-ledger discovery line, surface chain/conditions and add global search.
- **#61m (P2; open)** — OPS-14: health/readiness covering K8s API/watch/operator lease/heartbeat/reconcile/backup freshness; metrics links; validation drawer and conditions/log views.
- **#61n (P2; open)** — OPS-15: Idempotency-Key/operation resources/SSE, resourceVersion preconditions, transactional CRD persistence and typed conflict errors.
- **#61o (P2; open)** — OPS-10: schema-driven create/edit/scale/plan/delete forms or guarded YAML editor plus missing update/delete endpoints for all resource families.
- **#61p (P3; open)** — OPS-16: proxy `/ready`/metrics summaries, pod selection, durable console action history and tightening per-kind whitelists.
- **#61q (P3; open)** — OPS-17: dialog role/aria-modal/focus trap, nav aria semantics, reduced motion, table wrappers and responsive polish.
- **#61r (P3; open)** — OPS-18: cell health wall, global search/filter, bulk guarded actions, audit page/export, change history/rollback, config diff, secret preflight and SSE updates.

**#62 — runtime resilience and degradation follow-ups (P0/P1/P2; OrbStack health sweep 2026-12-15)**
The 2026-12-15 `match-quickstart` health sweep found live degradation behind a green manager
status: the market-data historical-bar writer stalled after TDengine query-memory exhaustion
(`bars_1s` latest 19:08Z, GBP/USD 13:19Z; 102 lagging symbols, ~694k dropped events, ~4.46M
`bar_gaps` rows), one symbol stayed quarantined after a transient TDengine feed-start failure, the
spot ingestor kept logging `Rejected(UnknownSequence)` retries after the earlier close-only
incident, the order BFF was restarted twice by `/health` liveness timeouts (exit 137, 2,078
connections dropped), and the options index-feed restarted 38 times on stale external quote data.
These are mainly software fault-handling, backpressure, readiness and observability gaps, with
lab capacity/configuration contributors; fail-closed trading guards stay intentional. The sweep
made no application changes.
- **#62a (P0; complete 2026-12-16, History)** — Market-data history, TDengine and fault resilience landed: bounded/paginated gap reconciliation, shared query timeout/circuit breaker/backoff/retry, `bar_state` compaction and closed-gap retention, `/health` degraded + `/ready` gating + `/metrics` history blocks, spool rewind after outage; live outage drill passed with no dropped events/rows.
- **#62b (P1; open)** — Transient dependency quarantine recovery and readiness consistency: retry feed-start failures with backoff and auto-clear when TDengine/feed recovers (discovery already emits the quarantined list/counters, but no auto-retry); make `/ready`, `/discovery/status`, manager symbols and alerts agree on quarantined symbols; regression test transient failure → recovery.
- **#62c (P1; complete 2026-12-16, History)** — Spot ingestion `UnknownSequence` retry, logging and metrics hardening: root-caused the engine-write/ledger-bind race and earlier amend-race close-only latch; deduplicated/rate-limited `ledger ingest stalled` WARNs with suppressed counts; added the ingestor status/metrics endpoint and retry/grace/close-only/cursor-lag metrics; proved lease handoff and restart fail-closed gate preservation; high-rate soak and live rollout passed.
- **#62d (P1; open)** — Order BFF `/health` liveness hang and availability hardening: find/remove the blocking path behind liveness/readiness timeouts that restarted `quick-orders`; make health/readiness cheap and isolated from event-hub/reload work; tune probes and graceful shedding; allow lab HPA/replica headroom where stateless; soak 148 targets/private sockets without probe failure.
- **#62e (P1; partial)** — Options pricer and index-feed dependency resilience: `/health` already returns 200 once a snapshot exists, source/checkpoint/contract-reload metrics and NATS reconnect exist; remaining are startup/no-snapshot liveness behavior, bounded retry/cache/source fallback, contract-reload dedupe, missing-mark warning throttling and an upstream outage → degrade → recover test.
- **#62f (P2; open)** — Worker reconnect and ledger-roll resilience: improve perp/spot worker and order-BFF leader/endpoint rediscovery and reconnect backoff during rolling updates (transient connection-refused warnings during the 22:51Z perp voter roll; the BFF gRPC channel hung after the ledger pod roll until the pod was restarted because a dead HTTP/2 connection was not detected); add keepalive/timeout reconnect and reduce warning noise; verify no dropped intents/settlements across a roll; investigate why the old perp voter entered backoff/startup failure before replacement.
- **#62g (P2; partial, overlaps #15/#61e/#61m)** — Resilience metrics, alerts and manager degradation truth: Prometheus alerts/component metrics exist for bridge, market-data, operator, ledgers, archives and pricer/ingestor/options workers; remaining are alerts/panels for quarantine age, history lag/dropped events/bar gaps, BFF probe failures/restarts, pricer source errors/index-feed restarts and worker reconnect failures, manager health degradation truth, and restoring the scaled-zero observability stack.
- **#62h (P2; open, overlaps #18a/#18b)** — Resilience fault-injection and recovery soak suite: scripted OrbStack drills for TDengine unavailable/memory pressure, stale or lost external quote feed, BFF health/probe load, ledger voter roll and ingestor restart; assert recovery, no silent data loss, bounded logs and clean alerts.

**#63 — BFF and market-data interface parity (P1/P2/P3)**
The 2026-12-16 read-only maker/trader interface review compared the three public conventions
(`/demo/api/*`, `/options/v1/*` and the borrowed Binance-shaped `/api/v3`, `/fapi/v1`,
`/eapi/v1` surfaces) and the `/md/ws`/REST market-data surface. It found durable client-order-ID
and lifecycle ambiguity, unsafe all-product mass-cancel scope, missing options query/history
filters, fabricated fill history fields, split private streams, incomplete status/error/rate-limit
contracts, feed-identity inconsistency and conflated market-data defaults for makers. The review
made no application changes; its findings are consolidated into #63a–#63n.
- **#63a (P1; complete 2026-12-16, History)** — Durable client-order-ID lifecycle and lookup: appended ledger place-with-client-id commands and per-ledger `client_order_ids` maps (spot snapshot v8, perp v9, options v4), same-parameter retries idempotent and conflicting retries `409 duplicate_client_key`, query/cancel/amend by `orderId` or `origClientOrderId` across replicas/restarts and client ids echoed on order/status/event projections.
- **#63b (P1; complete 2026-12-16, History)** — ACK/RESULT/FULL order responses and explicit lifecycle: `newOrderRespType=ACK/RESULT/FULL`, bounded `waitMs` capped at 2 s with compatibility defaults, explicit `PENDING_NEW`/`NEW`/`PARTIALLY_FILLED`/`FILLED`/`PENDING_CANCEL`/`PENDING_AMEND`/`CANCELED`/`REJECTED`/`EXPIRED` states, `202` only when unresolved after the wait, FULL fills on spot/perp/options, `/api/v3/order/cancelReplace`, `/fapi/v1/order` POST/DELETE/GET, rejected cancels clearing pending state, and timeout-never-REJECTED regressions. Overlaps #62d.
- **#63c (P1; complete 2026-12-16, History)** — Scoped mass-cancel and batch completion semantics: `/eapi/v1/allOpenOrders`, `/allOpenOrdersByUnderlying`, native `/options/v1/orders/cancel-all` and `DELETE /options/v1/orders` plus spot `DELETE /api/v3/openOrders` and `DELETE /fapi/v1/allOpenOrders` scope strictly by symbol/target/underlying/group/side/expiry, return per-order outcomes, cursor past 128 open orders and raise the options batch cap to 100 with scope-isolation tests.
- **#63d (P1; complete 2026-12-17, History)** — Options order, position and account query scoping: `/options/v1/orders` intersects symbol/target/underlying/group/side/expiry filters with cursor pagination (`before`/`cursor`, 1–512 limit, `X-Options-Next-Before`/`X-Options-Has-More`); `/options/v1/positions?underlying=` and `/options/v1/account?underlying=` return underlying-wide positions/account/aggregate margin without a target; `/eapi/v1/openOrders` walks all cursor pages per ledger with no 128-row truncation or cross-target duplicates; tests cover multi-contract filtering, >128 pagination and expiry-rotation snapshots.
- **#63e (P1; complete 2026-12-17, History)** — Real fill-level trade records for options history: options snapshot v5 persists user-side `OptionFillRecord` rows for both sides of every engine fill (keyed by `(log_index, ordinal, order_id)` with public tradeId, price/qty/notional, signed fee/asset, MAKER/TAKER, realized PnL, replicated taker timestamp and persisted clientOrderId); `/eapi/v1/userTrades` serves real fill rows with `orderId`/`fromId`/`startTime`/`endTime`/`limit` filters and `/eapi/v1/historyOrders` covers all lifecycle states with `orderId`/`startTime`/`endTime`/`limit` filters.
- **#63f (P1; complete 2026-12-17, History)** — Unified private user-data stream and listen keys: `/demo/api/private/stream`, `/private/stream` and `/ws/<listenKey>` resolve the product alias to one options or desk protocol; one shared `ListenKeyStore` (NATS JetStream KV when configured, process-local fallback) backs `POST/PUT/DELETE /api/v3/userDataStream`, `/fapi/v1/listenKey`, `/eapi/v1/listenKey` and `/options/v1/private/listen-key`, and revocation sends `listenKeyExpired` and closes both options and desk sockets. Both protocols send a connect `SNAPSHOT`; options reconnect replays a bounded 512-frame ring strictly after `afterSeq`/`cursor` with `seq`/`fid` dedupe and `RESYNC` on gaps, while desk reconnects keep exact-once `after_log_index`/`after_ordinal` backfill. Normalized `executionReport`/`ORDER_TRADE_UPDATE`/`ACCOUNT_UPDATE` frames carry `clientOrderId`/`intentId`/`eventId` (plus desk `logIndex`/`ordinal`); tests cover shared key lifecycle/revocation, option replay/gap/dedupe, desk normalized frame IDs and cursor backfill. Builds on #59.
- **#63g (P1; complete 2026-12-17, History)** — Canonical symbol, feed identity and precision metadata: `symbol`, `targetId`, `contractId`, `marketDataSymbol`, option terms and camelCase precision (`priceDecimals`/`priceTick`/`quantityDecimals`/`quantityStep`/`quoteDecimals`) now match across `/demo/api/backends`, `/demo/api/state`, all three `exchangeInfo` documents, `/options/v1` contract/chain/mark/state and `/md/info`; `/md/info` keeps `symbol` as the WS feed key and adds `apiSymbol`/`targetId`/`contractId` (with `symbol_id` opaque); `/demo/api/*` and `/options/v1/*` legacy aliases stay compatible; the control-plane registrations/target catalog carry the same identity fields.
- **#63h (P1; complete 2026-12-17, History)** — Explicit trading status, expiry and cutoff metadata: `tradingStatus` (`TRADING`/`CLOSE_ONLY`/`SETTLING`/`EXPIRED`/`HALTED`) plus `expiryDate`/`lastTradeTs`/`settlementTs`/`cutoffTime`/`priceTick`/`stepSize`/`multiplier` across spot/perp/options `exchangeInfo`, `/demo/api/backends`/`state`, native `/options/v1` contract/mark/state and `/options/v1/chain` rows; option close-only/settling/cutoff placements reject with `-2010` `contract_not_trading`; chain exposes `revision`/`updatedSince` with `ETag`/`If-None-Match` 304; spot/perp/options ledger close-only gates overlay BFF phases.
- **#63i (P1; complete 2026-12-17, History)** — Shared BFF error envelope and numeric codes: one `{code,msg,kind,retryable,retryAfterMs,data}` envelope with Binance numeric codes, correct HTTP status and `Retry-After: 1` on 429/503 across spot/perp/options routes, private handshake errors and `/demo/api`/`options/v1` legacy `error` compatibility; ambiguous timeouts are 504/-1007/`timeout` retryable and never `REJECTED`.
- **#63j (P1; complete 2026-12-17, History)** — Fast market-data profile, REST parity and options chain delta: the non-conflated fast profile (`/ws/<symbol>@...`), combined `/stream?streams=` wrapper, exact `SUBSCRIBE`/`UNSUBSCRIBE`/`LIST_SUBSCRIPTIONS` id echo/server errors and `resync` + `depthSnapshot` rules are documented and covered; gap recovery uses the new BFF REST snapshots. Added `/api/v3/depth|trades|historicalTrades|aggTrades|klines|ticker/24hr|ticker/bookTicker`, `/fapi/v1/depth|trades|historicalTrades|aggTrades|klines|ticker/24hr|ticker/bookTicker|premiumIndex|fundingRate|openInterest` and `/eapi/v1/historicalTrades` (options depth/trades/klines/ticker already existed). Klines proxy the market-data `/klines` with feed-symbol rewrite; mark/funding/OI prefer the perp mark view, then market-data premiumIndex, then replicated risk. Chain `revision`/`updatedSince`/`ETag` and canonical feed identity were exposed by #63h/#63g. Tests cover spot/perp endpoints, ticker/depth/trades/aggs, kline proxy symbol rewrite, mark/funding/OI plus fallback and options historicalTrades filtering.
- **#63k (P2; complete 2026-12-17, History)** — Order and fill history endpoint parity and pagination: added `/api/v3/allOrders`/`myTrades`, `/fapi/v1/allOrders`/`userTrades`/`income` with consistent `orderId`/`fromId`/`startTime`/`endTime`/`cursor` pagination and `X-Next-Cursor`/`X-Has-More`; spot order history reads durable ledger intents/views, perp history adds a read-only retained user-order page, and fills come from the retained engine event window with ledger ownership/client ids, deterministic trade ids, real fees/timestamps, and perp `realizedPnl` replayed over the retained fills. Income projects `REALIZED_PNL`/signed `COMMISSION` plus completed bridge `TRANSFER`s. Options `historyOrders` paginates with cursor/time/fromId filters, `userTrades` adds cursor paging over real replicated fill records, `bill` reads the ledger-wide transfer table once per user (deduped) with currency/recordId/time/cursor filters, and `exerciseRecord` projects ledger-wide settlement rows with the real expiry settlement timestamp/seq and filters.
- **#63l (P2; complete 2026-12-17, History)** — Unified rate-limit counters and order-count headers: one shared per-identity limiter across spot/perp/options/public REST (2,400 weight/min; 300 orders/10s; 1,200 orders/min) attaches `X-MBX-USED-WEIGHT-1M`, `X-MBX-ORDER-COUNT-10S` and `X-MBX-ORDER-COUNT-1M` to every success/error response, charges order-mutating requests, returns `429` (`-1003`/`-1015`) + `Retry-After: 1` on first violation and escalates repeated violations to `418`, and exposes `/api/v3/rateLimit/order` + `/fapi/v1/rateLimit/order` visibility; limit/weight/order-count semantics documented and tested.
- **#63m (P2; complete 2026-12-17, History)** — BFF and market-data interface conformance matrix: the review's ten lab acceptance checks are automated and mapped in `docs/BFF_MARKET_DATA_CONFORMANCE.md` with `scripts/bff-market-data-conformance.sh`. Added market-data REST `/api/v3/depth`/`/fapi/v1/depth` from the WS shadow book (stale 503), fast non-conflated depth/trade/optionMarkPrice and injected-gap resync/recovery tests, fresh-replica clientOrderId retries across spot/perp/options (perp duplicate now returns the bound order/sequence), scoped spot/perp mass-cancel side isolation and persisted client ids in outcomes, close-only reduce-only/cancel success, tightened real fill timestamp assertions, dispatcher-recovery from PENDING_CANCEL, and terminal cancel/amend frame ID tests.
- **#63n (P3; open, partial; 2026-12-17 enhancement slice landed)** — BFF and market-data enhancement suite: optional WebSocket trading API, OCO/order lists, MMP, portfolio/SPAN margin views (coordinate #46a D19), wider kline intervals, all-market streams and richer liquidation/ADL/options risk analytics; full Binance SDK auth/signing remains postponed under #37g/#1b. Landed slice: market-data `!miniTicker@arr`/`!ticker@arr` periodic sorted arrays over all live non-synthetic symbols with subscribe snapshot and `--all-market-interval-ms` (default 1000 ms, 0 disables), `/info` advertises configured `bar_intervals_ms` so wider `kline_<interval>` streams work when enabled on both engine/service, and BFF read-only `/fapi/v1/positionRisk` exposes isolated position size/entry/mark/uPnL/liquidation/margin plus additive `maintenanceMargin`/`equity`/`health`/`adlRank`. Remaining slices stay optional/deferred: WebSocket trading API, OCO/order lists, MMP, portfolio/SPAN margin (D19), richer options risk analytics and full Binance auth/signing.

**#43 — ledger scale and storage (P1; design complete, implementation deferred)**
Shared spot/perp design, sizing and target architecture:
[`docs/LEDGER_SCALE_DESIGN.md`](./docs/LEDGER_SCALE_DESIGN.md). The implementation is deferred to a
later phase (see “Deferred: ledger scale implementation”); keep the design in `docs/`.
- **#43c (deferred — P3 implementation)** — RocksDB/LSM `LedgerStore` under OpenRaft, checkpoint snapshots and crash/replay benchmark. Design decision recorded; implementation and 10M-row evidence deferred.
- **#43e (deferred — P3 implementation)** — Product-scoped user-range cells, sequence→cell router, clearing-account postings and shadow-cell migration. Design decision recorded; two-cell/cutover drill deferred.
- Completed #43a (terminal retention) and #43d (1M-account restart/soak; results in
  [`docs/PERFORMANCE.md`](./docs/PERFORMANCE.md#ledger-1m-account-restart-and-soak-43d)) are in
  History.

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
- Completed #37a/#37b/#37c/#37d/#37e/#37f are in History.

**#39 — ledger Raft/Kubernetes hardening (P1)**
- **#39b (P2; complete 2026-12-14, History)** — Clearing-tier HPA live scale/soak.
- **#39c (P1; blocked on #38)** — Database-failover drill. Done when a projector DB failover preserves the checkpoint.
- Completed #39a/#39b/#39d/#39e are in History.

**#13 — Profile A feed hardening (P1)**
- **#13a (P1; open)** — Aeron image-registration race. Done when concurrent registration is deterministic in the lab.
- **#13b (P2; open)** — Single-node multi-subscriber behavior. Done when two subscribers on one node receive identical frames.
- **#13c (P1; complete 2026-12-14, History)** — Source generations are readiness-gated: transport loss/restart, `GAP` and newer engine epochs hold all non-snapshot frames until a snapshot covers the observed frontier; old-epoch frames are dropped.
- **#13d (P1; complete 2026-12-14, History)** — The Aeron source runs a 15 s idle watchdog with one restart per stall episode, a single still-stalled warning, and a `source_watchdog_trips` metric; frames reset the episode.

**#18 — capacity and soak assurance (P2)**
- **#18a (P2; complete 2026-12-15, History)** — Load generator/local soak source/read-deadline fix plus the #18b large-frame and slow-consumer `1013` stress. Local soak runs without source-lifetime errors; B2/B7/B8 evidence is in [`PERFORMANCE.md`](./docs/PERFORMANCE.md#local-soak-and-18b-large-frameslow-consumer-follow-ups-18a-2026-12-15).
- **#18c (P2; open)** — Real NATS/Aeron ingestion under load. Done when both transports pass the same fan-out shape.
- **#18d (postponed — P3 until user management)** — Multi-host, TLS/auth capacity run. Done when one run covers multiple hosts with authentication enabled. Revisit after #1b/#40b.
- Completed #18b (aggregate tier and frame-byte budget; results in
  [`PERFORMANCE.md`](./docs/PERFORMANCE.md#websocket-aggregate-tier-and-frame-byte-budget-18b-2026-12-09)
  and [`MARKET_DATA_SOAK_DESIGN.md`](./docs/MARKET_DATA_SOAK_DESIGN.md#51-18b-follow-up-actions--aggregate-tier-and-large-frame-byte-budget))
  is in History; its B7/B8 follow-ups closed under #18a, and the B9 RSS/FD curve is optional profiling.

**#41 — ledger performance (P2)**
- **#41c (P2; open)** — Zero-copy codec, buffer pool and dedicated runtime. Done when measured against the current baseline.
- Completed #41a/#41b/#41d/#41e/#41f/#41g are in History; #41d results are in
  [`docs/ORDER_SYSTEM_BENCH.md`](./docs/ORDER_SYSTEM_BENCH.md#1m-account-ledger-grpc-soak-41d-2026-12-09).

**#7 — supply-chain and namespace hardening (P1)**
- **#7a (P1; complete 2026-12-13, History)** — All workflow actions and Dockerfile base images are pinned; `scripts/check-pins.py` gates CI, and `security.yml` runs the RustSec audit and publishes SPDX SBOMs.
- **#7b (P1; open)** — Restricted/default-deny namespaces and TDengine policy. Done when an unlisted namespace cannot reach the services.
- **#7c (P1; open)** — Namespace-scoped bridge/backup RBAC. Done when bridge/backup tokens cannot read unrelated namespaces.

**#14 — defence in depth (P1)**
- **#14a (P1; complete 2026-12-14, History)** — The manager accepts or generates `X-Request-ID`, echoes it on every response, logs it with method/path/status/latency, stores it on audit entries, includes it in error bodies and forwards it through the console proxies. The CSP/nonce, cross-origin mutation guard and `/events` long-poll admission are in History (#14b/#14c).

**#20 — incompatible-upgrade drill (P1)**
- **#20a (P1; open)** — Automation for backup/drain/stop/apply/restart/verify/re-enable. Done when one command runs the sequence.
- **#20b (P1; open)** — Ledger change-window dry run. Done when the ledger cell survives the automated drill.
- **#20c (P1; open)** — Engine change-window dry run. Done when one shard survives the automated drill.

### First OrbStack passes

#1a/#1c/#1d/#1e are the remaining P0 internal-security production gates, but they are only partly
reproducible in the lab. User-facing authentication (#1b), the signed API (#37g) and withdrawals
(#40b) are postponed with user management. The ranked queue above is the current round queue:
P0/P1 security, feed-correctness and rollout gates first, then the remaining P1 projection/auth
gates, then the options close-out and platform enablement (multi-node NATS is complete). The passes below are the
production-gate and mixed-evidence sequence, not a replacement for it. Completed #3/#6/#16/#5/#4/#22 work and the ledger foundation
are recorded in History.

1. **Platform security/rollout + feed correctness** — #20a automated incompatible-upgrade drill,
   #7b/#7c namespace/RBAC/default-deny and #13a feed race. These are the near-done P1 gates; #1a/#1c/#1d/#1e
   remain P0 production gates and cannot be fully verified on one host. The #54 supervisor family
   shard and risk/expiry worker supervisors are already live; its S3 dynamic catalog follows the
   landed #53a read model.
2. **Projection, service auth and multi-node NATS** — #38a PostgreSQL schema/projector, #40a
   ledger service auth, then #38b–#38e and #40c; #39c follows #38. #8 multi-node NATS is complete
   (History).
3. **Options close-out and performance** — #47 D4 is complete; the remaining options performance
   evidence is the #57 1M-position/snapshot acceptance rerun (P2 evidence).
4. **Feed evidence** — #33 Aeron publication lifecycle.
5. **Capacity/performance/product depth** — #18c feed ingestion load, #41c
   codec/runtime, #13b multi-subscriber, #15/#17/#24–#26/#31 evidence (#42 and #46g P2 read
   budgets are complete).
6. **Production-gate track** — #1a/#1c/#1d/#1e (P0), #9/#10 multi-host storage/fabric evidence
   (P1), #12 gateway decision (P2 deferred; P1 when triggered), and the postponed user-auth items.
   Run these when the lab/hardware or identity gate exists; do not let them block the P1/P2 lab
   queue.

The `P0`–`P5` phases inside the historical-bar design are implementation phases, not this file's
P0 defect priority; the historical-bar work (#17 active; #2/#3/#16 done in History) is P2 here.

## Caveats and deferral decisions

- **Options priority (#47–#57; #49c, #53a/#53b, #54-S3 and #57a–#57g complete):** options remains
  the top product track. The ledger, discovery, pricer, BFF/REST, expiry/risk workers, control
  plane, terminal, supervisor family shard and risk/expiry worker supervisors are live. The P0/P1
  security, feed-correctness and rollout gates in the ranked queue run first; within product work,
  do not start the deferred ledger-scale implementation (#43c/#43e), user management or optional
  perp-depth work ahead of the remaining options slices. A P0 correctness/security defect preempts
  everything. The remaining options piece is the #57 1M-position acceptance rerun; the #58
  options-ledger audit follow-ups are complete.
- **Gateway (#12):** no public gateway is built until a secured public edge (service TLS and, when
  user management exists, user authentication), packaging, a second non-Rust client or automated
  cutover requires it. The design stays in `docs/GATEWAY_ROUTING.md`; user auth is postponed.
- **Aeron Raft transport (#30):** not adopted; the gRPC/tonic transport is the only Raft
  transport. `docs/TRANSPORTS.md` is historical.
- **Local-lease semantics (#26, Raft matrix):** idempotency keys cover retries; `Place.client_order_id`
  and `Cancel`/`Amend.client_request_id` share one dedupe namespace, and a follower write returns a
  typed 503 with the leader address. Unkeyed mutations must not be blind-retried. `POST /events`
  consumers resume from `(log_index, ordinal)` and dedupe on `event_id`.
- **Control-plane truth (#1, #9, #28):** desired state stays in CRDs through the API server; never
  connect to etcd directly and never put WAL/snapshot/order-book/events/market data in etcd. Use
  Postgres/object storage only for audit, a query/read model or long-term history.
- **Observability (#15):** the lab stack is intentionally off to save memory requests; restore it
  before starting observability work or relying on alerts/dashboards.
- **Market-data plan (#22, #23, #33, #34, #18):** the reference path is live. U9's depth
  contiguity and sparse first-fill bars are in History (#22, 2026-12-01); multi-instance parity and
  the `/metrics` runbook are complete (#23, History); Aeron publication lifecycle is #33; bar
  `q`/wire v8 is deferred in
  #34 because the service derives kline `q` itself; the Linux pinned fan-out run left open by U15
  is in #18. The feed still has no bar timer, so a quiet market publishes no kline until a fill.
- **History writer rollout (#3; P2 residual):** live on `operator-v122`: all four writable history
  services run `history-arm64-v25` as one `Recreate` replica with an HPA capped at one and a bound 1 Gi
  `ReadWriteOnce` spool PVC; btcusdt wrote a spool file, rejected a higher fence, restarted, and
  replayed the post-cursor fill. Remaining: PVC quota/eviction behavior and a true two-writer
  split-brain drill.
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
  bootstrap fallback and `ledger-ha-lab.yaml` adds OrbStack node/pod access. Current images are
  ledger `arm64-v46` (wire 6), perp ledger `arm64-v23` (wire 8, three voters) and BFF `arm64-v49`.
  The ingestor initial-`EventsStatus` backoff and the `spec.httpWrites` guard are live; the
  2026-12-08 three-voter leader-kill, ingestor restart and BFF place/fill/cancel matrix passed
  (History). `fx-eu-02` is Reserved, so the `audusd`/`usdjpy`
  targets return `503` until that shard starts. The v31 rollout and live close-only/place/cancel
  evidence are in History; the coalescer and quarantine/readiness fixes are in the 2026-12-04
  entries there.

## History

- **2026-12-17 — Options expiry tabs/chains restored.** Re-applying the quickstart
  `OptionLedgerService` manifest had reset `spec.contracts` to the 20 static bindings while the
  generated 12-17/12-18/12-21 chains kept running; the operator could no longer materialize them
  because the planner re-centered the dates and hit immutable `TradingSymbol` conflicts, leaving
  the BFF catalog at 20 contracts and the terminal with only the 12-25 expiry. `options_chain`
  now recovers generated bindings from live `OptionSeries`/`TradingSymbol`/`SymbolDeployment` CRs
  (skipping delisted/settled dates) before planning, so manifest re-applies self-heal; the
  quickstart service was restored to 146/146 contracts and the terminal expiry strip shows
  All/12-17/12-18/12-21/12-25. `defaultOptionExpiry` now defaults a fresh page to the nearest
  expiry with a `trading` contract while keeping all listed expiries selectable. Added
  `recovers_generated_bindings_after_binding_list_is_reset` and
  `tests/optionLifecycle.test.ts`; rebuilt and rolled `quickstart-operator` and `quick-terminal`.

- **2026-12-17 — Reports directory cleanup.** Removed three superseded reports: the 2026-12-16
  BFF/market-data interface review (its #63a–#63m items are complete and the acceptance matrix
  lives in `docs/BFF_MARKET_DATA_CONFORMANCE.md`), the 2026-12-17 publish-images build review (the
  old per-target builder was replaced by `scripts/publish-images.sh`'s single-solve BuildKit
  bake), and the 2026-12-17 terminal/BFF symbol-API audit (its polling/routing findings were
  superseded by the #63g/#63h metadata landing, exchangeInfo catalog and quickstart ingress front
  door). Kept the current live terminal reviews
  `reports/2026-12-17-live-terminal-mm-trader-review.md` and
  `reports/2026-12-17-terminal-trader-experience.md`; inbound links/TODO references updated.

- **2026-12-17 — Quickstart 8080/8099/18081 ingress front door.** `deploy/quickstart/ingress.yaml`
  (included by the kustomization) declares the three quickstart Ingress hosts
  `terminal/console/orders.match-quickstart.example`. `scripts/quickstart-orbstack.sh` installs the
  shared ingress-nginx controller when needed and starts the detached Docker container
  `match-quickstart-frontdoor` (`--restart unless-stopped`) publishing loopback 8080 (terminal),
  8099 (control plane) and 18081 (order BFF, service port 24300); each listener rewrites `Host`
  and `Origin` so the manager/BFF same-origin checks accept browser mutations, and WebSocket
  upgrades stay open. `status` reports the container, `down` removes it, `--no-forward`/`--no-ingress`
  skips it, and `scripts/quickstart-port-forward.sh` is removed (legacy pids file cleanup kept).
  Live OrbStack verification: terminal 200, manager health 200, order BFF health 200, manager/BFF
  same-origin POSTs accepted (direct ingress loopback Origin refused with 403), `/md/ws` on 8080
  returned `101 Switching Protocols`, and no `kubectl port-forward` shells remain. README/README_CN,
  control-plane README, RUNBOOK and `tests/quickstart.rs` updated.

- **2026-12-17 — #42 leader-read-offload close-out; terminal Binance API/history cleanup.**
  #42's implementation (leader-anchored `ReadLinearizable`, follower `StreamEvents`, `min_applied_index`
  reads, follower-preferred ledger reads, `Prefetch`/`min_seq` barriers) was already landed; the
  remaining 1 Hz desk state-poll measurement was superseded by #59's event-driven terminal (one
  initial state read, then private-stream patches; payload ceilings measured 2026-12-14), and the
  follower-read benchmark row is recorded in `docs/PERFORMANCE.md` (2026-11-11). Closed #42.
  Terminal/API cleanup landed: the three Binance `exchangeInfo` documents are the single catalog
  source, `/demo/api/target-phases` and terminal `/md/info`/`/md/ready` calls are removed, BFF
  native routes are under `/api/v1/*` (legacy `/demo/api/*` aliases retained), and terminal
  Order/Trade history is request-based (manual **Refresh** button; no event-driven refetch). BFF
  trade history now caches the full retained engine fill window with stable timestamps, so spot
  `myTrades`/perp `userTrades` no longer drop fills older than the last 5k events. Quick image
  builder replaced `scripts/publish-images.sh` with the single-solve BuildKit bake path and merged
  `docker/orbstack.Dockerfile`; removed the quick-suffixed script/Dockerfile variants. The full
  eight-image `./scripts/publish-images.sh` run completed successfully and all `:0.0.38` tags were
  verified in the local Docker store.

- **2026-12-17 — #60c–#60r trading-terminal trader-review follow-ups (complete; #60s partial).**
  Completed the P1/P2/P3 terminal queue from `docs/TRADING_TERMINAL_REVIEW.md` (TERM-101/102/103/104,
  TERM-201/202/203/204/205/206/207/208, TERM-301/302/303/304/305):
  - **State/order isolation (#60c–#60e):** `useDesk` keys the snapshot and last report by
    `(target,userId)`, drops stale responses with a request generation gate, clears per-user
    resources immediately and fixes the `pendingRefresh` closure; 202 intents show an optimistic
    pending row and poll `/demo/api/orders/{intent}` until bound/terminal, and normalized private
    order frames (including nested perp `ORDER_TRADE_UPDATE.o`, now flattened) refresh/patch the
    book and unknown sequences. Ticket form, confirmation summary and result banner reset per
    product/target/user; spot Mid uses exact decimal helpers snapped to the tick (`#60q`); the
    ticket shows a review-before-post summary (side/symbol/price/qty/notional/margin) and clears the
    banner at submit start. Tests: `session`, `orderTracking`, `decimal`, `deskPatch` suites.
  - **Wallet/transfers (#60f/#60j):** the BFF spot `assets` read aggregates every spot-ledger asset
    advertised by the target catalog (including USDT/bridge collateral) through
    `spot_wallet_asset_codes`/`asset_balances`; Wallet validates against the exact source balance,
    floors Max to asset precision, maps plain-text 4xx and leg states, clears stale notices on
    route change, adds route/direction/date filters, pagination and CSV export, and shows a live
    mark/funding panel. Perp quick bridge gets Max spot/Max perp + validation; options Add margin
    gets exact available balance, quick percentages, Max floor, inline validation/friendly errors
    and live mark notifications. Tests: Rust `spot_wallet_asset_codes_include_perp_bridge_collateral`;
    terminal `transfers` suite (including Spot→Perp USDT / Spot→Options USD validation).
  - **Lifecycle/notifications/history (#60g/#60h):** header notification centre with unread count,
    optional WebAudio sound, history and clear; normalized fills/partial/cancel/reject/expire/amend/
    trigger and transfer notifications for spot/perp/options, live ticket banner transitions and
    explicit cancel-reason copy (including reasonless backend cancels as possible mark-band sweeps);
    documented the checkpoint band-sweep auto-cancel in `docs/perp/MARK_PRICE.md`. Orders panel now
    has per-user Trade/Order History sourced from `/api/v3|/fapi/v1 allOrders|myTrades|userTrades`
    with role, fee asset/amount, realized PnL, symbol, filters, cursor pagination and CSV; the raw
    engine event stream is a collapsed debug disclosure. Rust/private tests cover event frames;
    terminal `notifications`/`deskHistory` suites cover formatting/filtering/CSV.
  - **Book/chart/tape and perp conditionals (#60i/#60k):** friendly empty-book state hides the green
    badge and raw protocol note (debug only), precision defaults to the configured tick, `Book seq`
    uses depth/STATUS sequence, chart has sparse/empty guidance and tape side/size filters; order
    book Total toggles base/notional. Perp TP/SL/conditionals gained market-at-trigger vs limit
    execution (BFF accepts a positive reference price for a zero-price Market engine order;
    `ConditionalOrderView` exposes `order_type`), mark trigger reference with last-price explicitly
    shown unsupported, %-move/ROE helpers, OCO pair persistence + automatic partner cancel on
    trigger, conditional edit/replace, cancelled hidden by default and formatted tick/band
    validation. Tests: perp-ledger `market_at_trigger_conditionals_keep_a_reference_price_and_market_engine_order`,
    order-system perp entry test market conditional round trip, terminal `orderValidation`/
    `positionTpsl` suites.
  - **Options and marks/transfers consistency (#60l/#60m):** expiry filter scopes the ticket and
    auto-selects the nearest contract; lifecycle phase drives the badge/admission banner; intrinsic
    IV renders `n/a`; tiny leverage renders `<0.01x`; accepted orders force an overview refresh so
    margin/health records load; transient chain/contract 503s retry with bounded backoff.
    `ACCOUNT_UPDATE` preserves position marks and schedules reconciliation; Wallet keeps the
    mark/funding stream active and shows `—` instead of a fake `0.0000%`. Tests:
    `optionFormat`, `deskPatch`.
  - **Responsive/accessibility/chrome (#60n/#60o/#60p/#60r):** removed the 980 px desktop floor with
    a single-column narrow layout and mobile options bottom sheet, fixed wallet table clipping
    with scroll/wrapping, added focus-visible/sr-only/skip link, page h1 landmarks, aria labels,
    aria-live/status banners and visible focus; hotkeys (`?`, Alt+1–4, Alt+B/S, Esc) and cheat
    sheet, 25/50/75/100% quick buttons on spot/perp/options margin, debug toggle hiding frames,
    engine addresses, feed-source telemetry and raw notes, shared error/time formatters (UTC ISO
    dates/times, consistent grouping) and corrected ledger-backed copy; the GitHub star gate now
    has a persisted Skip/Continue-to-demo path. Terminal `npm run check`, `npm test` (all suites)
    and `npm run build` pass; `order_system` and `perp_ledger` fmt/clippy/tests pass; `check-docs.py`
    passes. The read-only symbol/API audit produced during this round was superseded by the
    #63g/#63h metadata landing and terminal catalog cleanup (report removed). Quickstart image
    version bumped to `0.0.38` for the terminal/order-system/perp-ledger rebuild. Working tree
    only, not committed.

- **2026-12-17 — #63n optional enhancement slice (partial, item stays open).**
  Market-data now publishes the Binance all-market arrays `!miniTicker@arr` and
  `!ticker@arr` from a periodic aggregator over every live non-synthetic symbol (sorted,
  hydrated on subscribe, `--all-market-interval-ms` default 1000 ms, `0` disables); `/info`
  advertises the configured `bar_intervals_ms` dynamically so wider live kline intervals such as
  `5m`/`15m`/`1h` are accepted when enabled on both the engine and the service. BFF adds
  read-only `GET /fapi/v1/positionRisk` projecting isolated position size/entry/mark/uPnL/
  liquidation/margin plus additive `maintenanceMargin`/`equity`/`health`/`adlRank`. Tests cover
  both all-market frames, configured kline subscription, `/info` filtering of synthetic owners
  and the position-risk projection. Optional WebSocket trading API, OCO/order lists, MMP,
  portfolio/SPAN margin views (D19), richer options risk analytics and full Binance SDK
  auth/signing (postponed under #37g/#1b) remain open by design; docs and `check-docs.py`
  updated.

- **2026-12-17 — #63m BFF and market-data interface conformance matrix (complete).**
  Mapped the interface review's ten acceptance checks to runnable lab evidence in
  `docs/BFF_MARKET_DATA_CONFORMANCE.md` and added `scripts/bff-market-data-conformance.sh` (all
  named tests pass without OrbStack). Market-data now serves REST `GET /api/v3/depth` and
  `GET /fapi/v1/depth` from the same shadow book/`lastUpdateId` as WS snapshots (`503` while
  depth is stale), with `rest_depth_matches_ws_snapshot_and_updates` and
  `gap_notice_resyncs_and_recovers_with_fresh_depth` proving injection → resync → snapshot/
  REST recovery. Added `fast_profile_delivers_non_conflated_depth_and_trades` and a fast
  `optionMarkPrice` assertion. BFF conformance fixes/tests: perp duplicate placement now returns
  the same bound accepted order/sequence instead of a 202 (spot/perp/options same-key retries
  exercised through fresh apps/states); spot cancelReplace resolves `origClientOrderId`;
  spot/perp mass-cancel reports persisted `clientOrderId`, proves symbol/side isolation and
  missing/unknown-symbol envelopes; options close-only proves reduce-only placement and cancel
  still succeed while new risk returns `-2010`; fill-history tests assert real timestamps equal
  persisted order timestamps while retaining tradeId/maker-taker/fee/asset checks; spot
  timed-out `PENDING_CANCEL` recovers to terminal after restarting a dispatcher; normalized
  cancel/amend frames retain client id/event cursor. Full order_system and market_data_system
  checks pass; docs synced (`order_system/README.md`, `market_data_system/README.md`,
  `API_REFERENCE.md`, `BINANCE_TERMINAL_PARITY.md`) and `check-docs.py` passes.

- **2026-12-17 — #63l unified rate-limit counters and order-count headers (complete).**
  Added `order_system/src/rate_limit.rs`: one cloneable per-identity limiter with one-minute
  request-weight (default 2,400), ten-second order (300) and one-minute order (1,200) windows.
  Default handles share one process-wide registry so a mapped user's spot, perpetual and options
  traffic accumulates into the same bucket (unsigned API-key traffic hashes the key; public
  traffic uses the `public` bucket); isolated limiters keep unit/custom tests independent.
  `DemoApp` owns the shared handle for `/api/v3/*`, `/fapi/v1/*` and public market-data REST;
  `OptionsApiState` defaults to the same shared handle (custom `with_max_weight` isolates). Every
  success/error response now carries `X-MBX-USED-WEIGHT-1M`, `X-MBX-ORDER-COUNT-10S` and
  `X-MBX-ORDER-COUNT-1M`; order-mutating requests (place/cancelReplace/cancel/delete/all-open
  cancel and eapi order/batch/allOpenOrders routes) charge the order counters, while public and
  history endpoints charge weights (spot/perp/options hand-written weights, public market-data
  read weights, history weights). First over-limit request returns `429` with the shared envelope
  (`-1003` weight / `-1015` order limit), `Retry-After: 1` and `retryAfterMs: 1000`; the next
  over-limit call in the same window escalates to `418` (`IM_A_TEAPOT`) with retry metadata;
  `418`/`-1015` were added to the shared error mapping and Retry-After handling.
  `GET /api/v3/rateLimit/order` and `/fapi/v1/rateLimit/order` return the current 10-second and
  1-minute `ORDERS` rows (`rateLimitType`, `interval`, `intervalNum`, `limit`, `count`). Tests:
  `rate_limit` unit coverage for windows/sharing/isolation/order-limit/429→418/headers,
  `eapi::tests::rate_limit_returns_retry_after` 429→418 headers, and
  `error_contract_test::unified_rate_headers_order_counts_and_rate_limit_visibility` exercises
  `eapi` + spot/perp rate-limit visibility, per-user order count increments and shared headers.
  Docs (`API_REFERENCE.md`, `OPTIONS_BINANCE_API.md`, `order_system/README.md`,
  `BINANCE_TERMINAL_PARITY.md`) and `check-docs.py` updated.

- **2026-12-17 — #63k order and fill history endpoint parity and pagination (complete).**
  Added spot `/api/v3/allOrders` and `/api/v3/myTrades`, perp `/fapi/v1/allOrders`,
  `/fapi/v1/userTrades` and `/fapi/v1/income`, all with `orderId` (exact), `fromId`, `startTime`/
  `endTime`, `limit` (1..=1000), `cursor`/`before` and `X-Next-Cursor`/`X-Has-More` headers.
  Spot order history lists retained ledger intents via the reconciliation projection plus batched
  full views (durable `clientOrderId`/`intentId` and stamped placement timestamps); perp history
  adds a read-only `orders`/`orders_before` ledger key over the retained order map (no snapshot or
  wire change) and decodes JSON-safe views in the client. Fill history attributes each retained
  engine fill to its ledger taker/maker order (client id, intent id, engine timestamp), derives
  deterministic `(log_index, ordinal)` trade ids and fees from the event's real fee asset, and
  replays per-user weighted-average position closes to produce per-fill realized PnL on perp
  `userTrades`; `income` combines those realized PnL/commission rows with completed perp collateral
  bridge transfers (`TRANSFER`) and filters/cursors on an opaque time:id key. Fixed spot/perp
  `PlaceTicket` orders to stamp `Order.timestamp = now_ms()` and unified FULL/order-event trade ids
  to include the event ordinal. Options `historyOrders` now cursor-pages `orders_filtered` with
  time/fromId/orderId filters and headers; `userTrades` adds cursor/before paging over replicated
  fill records; `bill` reads `bridges:user` once per user (deduped across contract targets) with
  currency/asset, recordId, fromId, time, limit and opaque cursor filters; `exerciseRecord` reads
  `settlements:<user>` once with real contract settlement timestamps/seq and symbol/time/cursor/
  limit filters. Tests cover spot allOrders/myTrades + filters/cursor, perp allOrders/userTrades
  realized PnL/income and HTTP headers/error envelopes, and options bill filtering/dedupe;
  docs (`API_REFERENCE.md`, `OPTIONS_BINANCE_API.md`, `order_system/README.md`,
  `BINANCE_TERMINAL_PARITY.md`) and `check-docs.py` updated.

- **2026-12-17 — #63j fast market-data profile, REST parity and options chain delta (complete).**
  Added `order_system/src/market_data_api.rs` and registered the spot/perp public REST projections:
  `/api/v3/depth|trades|historicalTrades|aggTrades|klines|ticker/24hr|ticker/bookTicker` and
  `/fapi/v1/depth|trades|historicalTrades|aggTrades|klines|ticker/24hr|ticker/bookTicker|
  premiumIndex|fundingRate|openInterest`. Depth/trades/aggregates/tickers project from the
  replicated engine book and retained event window (depth up to 200 engine levels; deterministic
  trade ids; oldest-first trades/historicalTrades/aggregates; `priceChangePercent` in percentage
  units); klines validate and proxy to the target's configured market-data `/klines` with the feed
  symbol substituted; perp `premiumIndex`/`fundingRate`/`openInterest` prefer the configured mark
  service, then market-data `/fapi/v1/premiumIndex`, then the replicated perp risk checkpoint
  (`instrument_risk`/`MarkPoint`), reporting `503` shared-envelope errors when unavailable.
  Added `GET /eapi/v1/historicalTrades` reading the retained engine event window with
  `fromId`/`limit` oldest-first and the existing `/eapi/v1/trades` row shape. Documented the fast vs terminal public WS profile, control `id`
  correlation and error codes (`0`/`2`), and the `resync` -> clear book -> REST depth snapshot /
  `depthSnapshot` recovery path in `API_REFERENCE.md`, `order_system/README.md`,
  `market_data_system/README.md` and `OPTIONS_BINANCE_API.md`; existing chain
  `revision`/`updatedSince`/`ETag` and canonical feed identity (#63g/#63h) cover maker polling.
  Tests in `order_system/src/market_data_contract_test.rs` cover both products' endpoints,
  ticker/book/aggregate shapes, `fromId` filters, kline symbol rewrite and mark/funding/OI plus
  market-data fallback; `options_order_entry_test` covers options `historicalTrades`. Docs and
  `check-docs.py` updated.

- **2026-12-17 — #63f unified private user-data stream and listen keys (complete).**
  Shared `ListenKeyStore` (NATS JetStream KV when `--nats-url` is set, process-local fallback
  otherwise) now backs the spot `POST/PUT/DELETE /api/v3/userDataStream`, perp
  `POST/PUT/DELETE /fapi/v1/listenKey`, options `/eapi/v1/listenKey` and native
  `/options/v1/private/listen-key` routes, with `userId`/`listenKey` query, form and JSON parsing,
  live-key reuse, 60-minute keepalive and revocation hooks. `DeskKeyRegistry` and the options hub
  hook into `ListenKeyStore::on_revoke`, so DELETE or expiry sends `listenKeyExpired` (with `u`
  and reason) and closes every local socket carrying the key. `/private/stream`,
  `/ws/<listenKey>` and `/demo/api/private/stream` now share one handler that resolves the
  target/product alias to options or desk and defaults `/private/stream` to options when an
  options target exists; both protocols accept a listen key, while legacy `user_id` remains for
  the demo desk trust model. Options reconnects accept `afterSeq`/`cursor`, replay a bounded
  512-frame per-user ring strictly after the cursor before the connect `SNAPSHOT`, dedupe replayed
  and live frames by a connection-unique `fid`, and emit `RESYNC` when the cursor is out of
  range; all option frames carry `seq`. Desk sockets send a connect `SNAPSHOT` (assets) and keep
  exact-once `after_log_index`/`after_ordinal` EventHub backfill. Normalized
  `executionReport`/`ORDER_TRADE_UPDATE`/`ACCOUNT_UPDATE` frames now carry explicit
  `clientOrderId`, `intentId`, `eventId` and desk `logIndex`/`ordinal`, with real ledger intent
  ids resolved for spot/perp orders. Tests cover shared listen-key create/keepalive/delete across
  products, revocation hooks and desk socket close, option replay/dedupe/gap behavior, product
  alias selection, enriched order frames and event-hub cursor backfill. Docs (`API_REFERENCE.md`,
  `OPTIONS_WEBSOCKETS.md`, `OPTIONS_BINANCE_API.md`, `BINANCE_TERMINAL_PARITY.md`,
  `order_system/README.md`) and `check-docs.py` updated.

- **2026-12-17 — #63i shared BFF error envelope and numeric codes (complete).**
  Added `order_system/src/error.rs` with one `{code,msg,kind,retryable,retryAfterMs,data}` envelope
  and a shared Binance code/kind/retryability mapper. `/api/v3/*`, `/fapi/v1/*` and `/eapi/v1/*`
  return it at the top level (eapi keeps `reason`), mapping previously unmapped perp/options and
  timeout failures to correct statuses/codes (`429/-1003`, `503/-1001`, `504/-1007`, `-1121`,
  `-1018/-2018`, `-2010`, etc.); `429`/`503` now emit `Retry-After: 1` and `retryAfterMs: 1000`
  from every builder. Native `/options/v1/*` and `/demo/api/*` keep the legacy
  `error: {kind,message,leader_id,leader_addr}` wrapper while also exposing the shared top-level
  fields and enriched `error` fields; private WebSocket handshake failures keep their `error`
  string plus the shared envelope and Retry-After. Ambiguous timeouts map to `timeout`/`-1007`/
  `retryable: true` and never report `REJECTED`; options ledger transport failures now map to
  `503/-1001` instead of `502`. Fixture tests (`error_contract_test`) cover spot/perp/options
  routes, `/demo/api` compatibility, 429 admission headers, 503 dependency headers and timeout
  envelopes; existing order timeout tests still return pending states. Docs/`check-docs.py`
  updated.

- **2026-12-17 — #63h explicit trading status, expiry/cutoff metadata and chain conditioning (complete).**
  Added `tradingStatus` (`TRADING`/`CLOSE_ONLY`/`SETTLING`/`EXPIRED`/`HALTED`) with one shared
  mapper over BFF effective phases, ledger contract status and expiry/cutoff timestamps; spot/perp
  and options `exchangeInfo`, `/demo/api/backends`/`state`, native `/options/v1` contract/mark/
  state and every `/options/v1/chain` row now carry it alongside `expiryDate`/`lastTradeTs`/
  `settlementTs`/`cutoffTime` (`lastTradeTs - cutoffMs` when rendered from OptionExpiry),
  `priceTick`/`stepSize`/`multiplier` and precision aliases. The control-plane target catalog
  projects `optionsMultiplier`/`optionsLastTradeTs`/`optionsSettlementTs`/`optionsCutoffTime`; the
  BFF fills them from the ledger contract when a target omits them. Not-trading, close-only,
  settling or post-cutoff option placements return `options_contract_not_trading` /
  `/eapi/v1` `-2010` (`reason: contract_not_trading`) while cancels/reduce-only remain ledger-gated;
  draft contracts now use the same typed rejection. The BFF phase overlay now also covers the
  replicated perp and options close-only gates. `/options/v1/chain` adds family `revision`,
  newest-row `updatedSince`, and a hash `ETag` with `If-None-Match` → `304 Not Modified`. Tests:
  spot/perp/options integration tests assert status/timestamps/stepSize, perp gate overlay,
  close-only `-2010` rejection and chain ETag 304; state unit tests cover the status mapping matrix.
  Docs and `check-docs.py` updated.

- **2026-12-17 — #63g canonical symbol, feed identity and precision metadata (complete).**
  Published one identity/precision contract across `/demo/api/backends`, `/demo/api/state`, all
  three `exchangeInfo` documents, native `/options/v1` and market-data `/md/info`: `symbol`
  (canonical public API symbol), `targetId` (internal BFF target id), `contractId` (options
  contract id), `marketDataSymbol` (feed/topic key), option terms
  (`underlying`/`underlyingCode`, `expiryDate`, `strikePrice`, `side`, `multiplier`) and camelCase
  precision (`priceDecimals`/`priceTick`/`quantityDecimals`/`quantityStep`/`quoteDecimals`) with
  Binance filters retaining `tickSize`/`stepSize`. `BackendInfo` resolves effective precision from
  the replicated symbol config or option contract when a target file omits it; options targets
  publish `marketDataSymbol` again (no longer omitted) and the renderer/target catalog carry
  `optionsMultiplier`. `/eapi/v1/exchangeInfo` now reports the internal target id as `targetId`
  (not the public symbol) and adds the shared metadata. `MarketDataRegistration` and `/md/info`
  carry `target_id`/`contract_id`/`market_data_symbol`/`api_symbol` and `quote_decimals`;
  `/md/info` keeps `symbol` as the WS topic key, adds `marketDataSymbol`/`apiSymbol`/`targetId`/
  `contractId` plus flat terms/precision, and treats `symbol_id` as opaque. Terminal types and
  option-feed resolution prefer explicit `contractId`/`marketDataSymbol`; `/demo/api/*` keeps
  `id`/`target` and snake_case precision aliases and `/options/v1/contract` keeps
  `qtyStep`/`stepSize`. Tests: order-system spot/perp/options integration tests assert every
  surface; market-data discovery/info tests assert identity/precision metadata; control-plane
  render tests assert registration/target metadata. Docs and `check-docs.py` pass.

- **2026-12-17 — #63d options order/position/account query scoping and pagination (complete).**
  Added `orders_filtered` (user, open flag, contract set, side, exclusive `created_seq` cursor,
  limit) and `account_underlying` (underlying-wide account, positions and aggregate margin across
  contracts) read keys/client methods to the options ledger. Native `/options/v1/orders` now
  intersects `symbol`/`target`/`underlying`/`group`/`side`/`expiry_ts` filters, groups matched
  targets by ledger endpoint, rejects limits outside 1–512 and pages with `before`/`cursor`
  (`X-Options-Next-Before`/`X-Options-Has-More`). `/options/v1/positions?underlying=` and
  `/options/v1/account?underlying=` work without a contract target; account returns
  underlying-wide positions and summed initial/maintenance margin/health across all contracts.
  `/eapi/v1/openOrders` cursor-walks every open order on the matched contracts instead of
  per-target 128-row pages that duplicated ledger-wide rows. Tests: order-system mass-cancel
  test asserts symbol/underlying/side/group/expiry isolation, 150-order cursor paging, eapi
  openOrders 150 unique rows, and positions/account across two QQQ expiries while a SPY
  position stays outside the scope. Docs updated.

- **2026-12-17 — #63e real fill-level options trade history (complete).**
  Added replicated user-side `OptionFillRecord` history to `options_ledger` state:
  each engine fill records both the buyer and seller sides keyed by
  `(log_index, ordinal, order_id)` with `trade_id`, order/counterparty ids, user, contract,
  user side, price/volume/gross notional, signed fee + fee asset, `MAKER`/`TAKER` role, realized
  PnL from the position leg, replicated taker timestamp and persisted `clientOrderId`; retention is
  bounded by `FILL_RECORD_LIMIT = 200_000` and removed contracts prune their fills. Snapshot is
  now **v5** (`CanonicalStateV4` and v3/v2 load with empty fill history); the read key
  `fills:<user>:<contract>:<order_id>:<from_id>:<start_ms>:<end_ms>:<limit>` and client method
  `fills` support orderId/fromId/startTime/endTime/limit filtering newest-first. `/eapi/v1/userTrades`
  now returns real per-fill rows (`tradeId`, `orderId`, `intentId`, `clientOrderId`, price,
  quantity, `quoteQty`, signed `fee`/`feeAsset`, `liquidity`, `realizedProfit`, replicated `time`)
  and accepts `orderId`/`fromId`/`startTime`/`endTime`/`limit`; `/eapi/v1/historyOrders` no longer
  drops non-terminal orders and filters by `orderId`/`startTime`/`endTime`/`limit`. Tests:
  options-ledger `fill_records_capture_both_sides_filters_and_realized_pnl` and
  `v4_snapshot_loads_without_fill_history`; order-system options BFF assertions cover real
  maker/taker rows, client ids, tradeId/orderId separation, orderId/fromId/time/limit filters and
  historyOrders filtering. Docs/version badges updated; full options-ledger and order-system
  fmt/clippy/test checks pass.

- **2026-12-16 — #63c scoped mass-cancel and batch completion (complete).**
  Added cursor-based option order reads (`open_orders_before`/`orders_before` read keys and
  client methods) and a shared mass-cancel scope resolver over symbol/target/underlying/group/
  side/expiry, rejecting an empty filter. `OptionsEnforcement::cancel_open_orders` walks 128-row
  pages until empty and returns `{cancelled,pending,errors}` per-order outcomes with persisted
  client ids; `DELETE /options/v1/orders`, `POST /options/v1/orders/cancel-all`,
  `/eapi/v1/allOpenOrders`, `/eapi/v1/allOpenOrdersByUnderlying` and `DELETE /eapi/v1/batchOrders`
  use it, and the eapi batch cap rose to 100. Spot/perp `cancel_all_orders_inner` pages the
  owner's open orders and cancels each with per-order outcomes; `/eapi/v1/batchOrders` and
  `DELETE /eapi/v1/openOrders`-style all-open routes isolate other symbols/underlyings.
  Tests: order-system `options_mass_cancel_is_scoped_and_paginates_past_128` (150 orders,
  repeat pending outcomes, underlying+side, group/expiry, 11-order eapi batch); docs updated
  (`docs/API_REFERENCE.md`, `docs/options/OPTIONS_BINANCE_API.md`, `order_system/README.md`).

- **2026-12-16 — #63a durable clientOrderId lifecycle and origClientOrderId lookup (complete).**
  Appended `PlaceIntentWithClientOrderId`/`PlacePerpIntentWithClientOrderId`/
  `PlaceOptionIntentWithClientOrderId` command variants and per-ledger `client_order_ids`
  maps (spot snapshot v8, perp v9, options v4; older snapshots load with empty maps) and
  persisted the original client id on every order view/status/event projection. Same-parameter
  retries return the existing intent/order, conflicting parameters return `409` (`-2010` in
  eapi), and perp gained the JSON-safe `order_by_client_key` read key/client method. Query,
  cancel and amend resolve by `orderId`/`intentId` or `origClientOrderId` across fresh BFF
  replicas and restarts. Tests: spot/perp/options snapshot round-trips (v8/v9/v4), ledger-order
  entry replica/conflict assertions, perp client-key lookup and options eapi/native persisted
  client-id assertions; docs/version badges updated and `scripts/check-docs.py` passes.

- **2026-12-16 — #63b ACK/RESULT/FULL responses, explicit lifecycle and bounded waits (complete).**
  `/api/v3/order`, `/api/v3/order/cancelReplace`, `/fapi/v1/order` (POST/DELETE/GET) and the
  options `/eapi/v1/order` surface now accept `newOrderRespType=ACK|RESULT|FULL` with bounded
  `waitMs`/`wait_ms` capped at 2 s (`MAX_ORDER_WAIT_MS`; omitted response type keeps the
  backend `--order-wait-ms` compatibility default, explicit RESULT/FULL defaults to 1 s).
  Cancel/amend tickets and routes share the bounded wait and return `202`/`PENDING_NEW` or
  `PENDING_CANCEL`/`PENDING_AMEND` only when unresolved; timeouts are never `REJECTED`. All
  order surfaces project the explicit lifecycle enum (`PENDING_NEW`, `NEW`, `PARTIALLY_FILLED`,
  `FILLED`, `PENDING_CANCEL`, `PENDING_AMEND`, `CANCELED`, `REJECTED`, `EXPIRED`). FULL returns
  fill rows from engine events (tradeId, price, qty, fee/asset, maker) for spot/perp/options.
  Added atomic `/api/v3/order/cancelReplace` (`STOP_ON_FAILURE` aborts before placement when the
  cancel is not terminal; `ALLOW_FAILURE` proceeds). Appended options-ledger
  `RejectCancelIntent`, which clears `cancel_pending` and retires the cancel outbox record
  without closing the order when the engine rejects a cancel; spot/perp rejections already
  clear pending state and BFF responses now surface `cancel_rejected`/`409` instead of a stuck
  pending cancel. Tests: order-system ledger/perp/options entry tests cover explicit waits,
  FULL fills, cancelReplace success/abort, pending cancel/amend and timeout-never-REJECTED;
  options-ledger unit test covers `RejectCancelIntent`; full fmt/clippy/`cargo test` pass for
  order-system, options-ledger (and the other ledgers where touched).

- **2026-12-16 — BFF and market-data interface review folded into TODO (#63).** The read-only
  maker/trader review compared `/demo/api/*`, `/options/v1/*`, the borrowed Binance-shaped
  `/api/v3`, `/fapi/v1` and `/eapi/v1` REST surfaces, the split private streams and
  `/md/ws`/REST market data. Its findings
  are consolidated into #63a–#63n: P1 clientOrderId/lifecycle, scoped mass-cancel/batch,
  order/position and real fill-history queries, unified private stream, canonical
  symbol/feed/status/error contracts and fast market-data/REST parity; P2 history-endpoint parity,
  rate-limit headers and conformance evidence; P3 optional API enhancements (full Binance SDK
  auth/signing stays postponed under #37g/#1b). The ranked queue, priority counts, summaries and
  round-sized work breakdown now track the new parent. No application code was changed by the
  review.

- **2026-12-16 — §2.6 cross-crate Rust duplication cleanup.** Added the lightweight `shared/`
  Cargo workspace with two path-dependency crates: `matchengine-service`
  (`shared/service/`: Kubernetes `Lease` client/manager shared by the ledger ingestor and
  market-data history writer with dynamic symbol add/release; `now_ms`; shared
  SIGINT/SIGTERM `shutdown_signal`/`shutdown_signal_io` used by the ledger/perp/options binaries,
  market-data main and engine main; strict and optional-host action-header/Origin guards used by
  the engine console, ledger console and order-system mutation routes) and
  `matchengine-ledger-kit` (`shared/ledger-kit/`: versioned postcard `WireCodec` framing shared by
  all three ledgers with their existing wire versions retained; generic Raft gRPC transport,
  channel profiles, stream-append piping, snapshot chunking/staging and no-op network; the three
  Raft proto packages kept under their existing names `matchengine.ledger.raft.v1`,
  `matchengine.perp.raft.v1` and `matchengine.options.raft.v1`; generic submit coalescer/group
  commit; shared `forward_status`/`api_addr_from_raft`; snapshot timer helper; generic
  collateral-bridge worker state machine/CLI helpers with product hooks and a spot-ledger
  `SpotBridgeClient` implemented once in `ledger`). Product command/response/snapshot/JSON types, wire/snapshot
  versions, proto API packages and release trains are unchanged. `bridge.rs`/`lease.rs`/`submit.rs`/
  `wire.rs`/`network/{mod,grpc}.rs` in the ledgers are now thin bindings/re-exports; perp/options
  `bridge` and `perp-bridge`/`options-bridge` behavior kept (shared state machine still drives
  both CLIs). Dockerfiles and `publish-images.sh` build engine/ledger/market-data/order-system
  images from the repo root and copy `shared/`; the engine Dockerfiles now use the repo-root
  context. CI gains shared-crate fmt/clippy/`--locked` test and MSRV checks; the supply-chain
  workflow audits the additional `shared/Cargo.lock` (nine lockfiles). Focused shared unit tests
  cover Lease renew/expiry/RFC3339/clock handling and manager handoff, wire framing edge cases,
  submit coalescing/order/weights/errors, redirect metadata, bridge deposit/withdraw transitions
  and failure paths, and snapshot-due/timer timing. Deliberately kept product-local for now:
  `dispatch.rs`, `client.rs`, `api.rs`, `status.rs`, console schema/CSS, snapshot framing,
  leader-aware clients, per-product test harnesses and fee estimates; the proposed
  `matchengine-types`/`matchengine-marketdata-wire`/`matchengine-testkit` crates, a root virtual
  workspace and per-product CLI arg-parser dedup remain follow-ups (see `docs/SHARED_COMPONENTS.md`).
  Checks: shared fmt/clippy/`--locked` tests; ledger, perp/options ledgers, market-data system,
  engine, order-system fmt/clippy/tests; `check-docs.py`, `check-pins.py`, `git diff --check`.

- **2026-12-16 — §2.7 docs consolidation and non-adopted benchmark cleanup.** Condensed the
  superseded design/review/audit documents while keeping durable decisions, migration contracts,
  open items and links: `docs/spot/IN_MEMORY_ASSET_MANAGEMENT.md`, `docs/DEMO_ORDER_SYSTEM.md`,
  `docs/THIRD_PARTY_INVESTIGATION.md`, `docs/perp/PERPETUAL_DESIGN.md`, `docs/AERON_SOLUTION.md`,
  `docs/spot/LEDGER_RAFT_IMPLEMENTATION.md`, `docs/options/OPTIONS_SYSTEM_SURVEY.md`,
  `docs/MARKET_DATA_SYSTEM_AUDIT_2026-11-30.md`, `docs/RAFT_REVIEW.md` and `docs/CODE_REVIEW.md`
  (all current contracts remain in `ledger/README.md`, `perp_ledger/README.md`, `options_ledger/README.md`,
  `order_system/README.md`, AGENTS and the product READMEs; status/version claims cross-checked and
  stale statuses fixed in AGENTS/options_ledger README). Removed the two non-adopted book-layout
  prototype benches plus their `[[bench]]` entries; measured conclusions remain in
  `docs/PERFORMANCE.md` and the `apply_path`/`book_replay`/`replay_mix` gates are untouched.
  Updated inbound/outbound links and descriptions across READMEs and product docs, kept all Chinese
  documentation and synced `README_CN.md`, `docs/zh-CN/PERFORMANCE.md`, `docs/zh-CN/API.md`,
  `docs/zh-CN/MATCH_RESULTS.md` and `docs/zh-CN/PROJECT_STRUCTURE.md`. Checks: no remaining
  prototype references outside the audit report; Markdown relative-link scan clean across the
  repository; `python3 scripts/check-docs.py` and `check-pins.py`; engine bench target check;
  `git diff --check`.

- **2026-12-16 — #60b TERM-002 options quote freshness and stale_risk recovery (complete).**
  The options ledger now accepts a short's `expected_risk_epoch` inside a bounded
  `RISK_EPOCH_ACCEPT_WINDOW` (5) behind the current replicated checkpoint epoch and continues
  rejecting stale/future shorts with `stale_risk`; paid-in-full buys and reduce-only orders do not
  depend on the checkpoint epoch, and the quote is recomputed at apply time with
  `max_initial_margin`/close-only/mark gates still enforced. The terminal shows quote age, quietly
  refreshes the priceable quote every 4 s, and on `options_stale_risk` re-quotes and retries the
  submit exactly once before showing the “review and submit once more” copy
  (`trading_terminal/src/lib/optionQuote.ts`, `OptionTicket.tsx`); actionable copy covers both the
  typed envelope and legacy message errors. Tests: options-ledger
  `risk_epoch_window_accepts_recent_quotes_and_rejects_stale_or_future`; order-system
  `options_order_entry_test` waits >2 s across advancing checkpoints and submits the old epoch
  successfully (then verifies the typed stale/future rejection); terminal
  `optionQuote.test.ts` covers age formatting, detection and bounded retry-once; options-ledger
  full fmt/clippy/tests (86 lib + 16 e2e + HA/pipeline/pricer/status/workers) and order-system
  full fmt/clippy/tests (130) pass. Live OrbStack: checked `matchengine-order-system:0.0.42`
  already carries the latest production order-system source (built after the last source edit) and
  `matchengine-trading-terminal:0.0.51` carries the terminal changes; rolled
  `matchengine-options-ledger:0.0.36` across the options-ledger CR, worker supervisor and pricer
  (resource floor already `256Mi/1Gi`). Live probe: quote `risk_epoch=162912` at 7.5, waited 2.5 s,
  submitted user 1 sell 1 `QQQ-261216-625-C` with the old epoch — accepted and bound at engine
  sequence 312 with `risk_epoch=162915` (3 epochs inside the window), then cancelled to
  `Cancelled` and released the hold.

- **2026-12-16 — #62c spot ingestion retry, logging and metrics hardening (complete).**
  Root cause: engine fills become visible before the dispatcher's separate ledger bind entry, so
  a healthy high-rate stream intermittently sees `Rejected(UnknownSequence)` (live spot-sim
  produced 13–21 WARNs per 30 s while the cursor advanced); the earlier >5 s close-only stall was
  a fill racing a pending amend whose gate stayed latched after the late confirmation. The
  ingestor now deduplicates `ledger ingest stalled` per error class at most once per
  `--stall-log-interval-ms` (`INGESTOR_STALL_LOG_INTERVAL_MS`, default 30 s), logging structured
  cursor/tail/lag/attempts/grace/suppressed/recovery/close-only fields; short bind races are
  metric-only and >1 s stalls emit a recovery INFO. Close-only publication is properly throttled
  (no longer reset on page fetch, which had re-submitted the gate every retry) and a late bind
  never auto-clears the gate. `IngestStats` adds retry/grace/close-only/stall/recovery/standby/
  cursor-lag counters, and `ingestor --status-addr` serves `/health`, `/ready` and
  `ledger_ingest_*` Prometheus metrics; the dispatcher binds each coalesced engine `Batch` chunk
  before sending the next, and the renderer gives spot ingestors `--status-addr
  0.0.0.0:<apiPort+3>` (7103 in the lab), scrape annotations, probes and an observability policy
  rule. Tests: ledger 83 lib tests (including bind-race/grace/close-only throttle/cursor-lag and
  a 100-page/300-rejection soak asserting 1 WARN, 299 suppressed and 0 close-only),
  `ingest_handoff` (Lease handoff + snapshot restart preserve the fail-closed gate and a late bind
  does not reopen it), full integration/cluster/status/backup suites, fmt/clippy; operator 0.0.40
  unit/render tests cover failed-container recovery and resource escalation. Live OrbStack:
  rolled `matchengine-ledger:0.0.38` (voter/dispatcher/ingestor), `quickstart-operator` and
  `quickstart-manager` `0.0.40`; operator logged `resource_recoveries=1`, persisted the options
  voter floor `384Mi/96Mi → 1Gi/256Mi` to the CR and rolled the stale option voter (also left
  `quick-perp-ledger` at its `512Mi/2Gi`). Spot ingestor live `/metrics`: `lease_held=1`,
  `pages=547`, `events=305`, `applied=290`, `failures=27`, `unknown_sequence_retries=27`,
  `grace_expired=0`, `close_only=0`, `stall_warnings=4`, `suppressed=23`, `recoveries=27`,
  `cursor_lag=0`, cursor `129191→129474`; structured WARNs only every ~30 s with suppressed counts
  (2 in ~60 s) versus 13–21/30 s before, standby polling observed during Lease handoff, and
  `/health`/`/ready`/`/metrics` verified on the pod.

- **2026-12-15 — #60a TERM-001 spot gate/phase consistency and live recovery (complete).**
  The ledger now exposes the replicated close-only gate through `LedgerApi.GetTargetStatus`
  (`TargetStatusRequest`/`TargetStatusResponse`, postcard `Option<TargetStatus>`); the BFF caches
  it for 500 ms and overlays it onto `phase` for ledger-enforced spot targets: closed →
  `close_only`, unreadable → `unavailable`, otherwise the configured phase. `/demo/api/backends`,
  `/demo/api/target-phases`, `/demo/api/state` and `/api/v3/exchangeInfo` (`status: BREAK`,
  `isSpotTradingAllowed: false`) agree. The terminal now refreshes the compact phases on Spot,
  Perp and Options, shows a clear “Trading unavailable / close-only” banner, disables spot
  Buy/Sell tabs, ticket fields and submit (perp keeps reduce-only closes), and maps
  `409 ledger_rejected` `target_closed` to “This market is temporarily closed for new orders.
  Existing orders can still be cancelled.” while refreshing phases. `order_system` and ledger
  tests cover the RPC, phase surfaces, closed-order rejection and “phase=trading implies the
  ledger accepts a minimum order”; terminal `deskErrors`/`marketPhase` tests, `tsc` and the Vite
  build pass. Live OrbStack verification with ledger `0.0.36`, order-system `0.0.41` and terminal
  `0.0.49`: closing target 1 via `ledger-cli close-target` made every phase surface report
  `close_only`/`BREAK` and a minimum spot order return `409 target_closed`; reopening restored
  `trading`/`TRADING`, two minimum orders rested (buy 1.20 / sell 1.30) beside the live ladder
  (6 bids/6 asks), and the served bundle contains the new banner/error copy. Live verification
  also exposed an engine dedupe-key collision when an order was reduced and then amended back to
  a previously requested size at the same price/sequence: the duplicate response left
  `pending_amend` unconfirmed and a queued cancel deferred forever. `engine_amend_key` now hashes
  the previous open volume (`ledger` + inline BFF callers updated, unit test added); the stuck
  live cancel was recovered by cancelling engine sequence 144102 and letting the ingestor settle
  it, and ledger image `0.0.37` carries the fix. Rolling `0.0.37` also showed the BFF's ledger
  gRPC channel hanging on the dead pod connection until `quick-orders` was restarted (tracked in
  #62f); after that restart phases are `trading`/`TRADING`, `/demo/api/assets` responds, outbox is
  clean (`pending=0`, lag `0`) and the live book is two-sided (5 bids / 5 asks). Working tree only,
  not committed.

- **2026-12-16 — #62a market-data history/TDengine resilience (complete) and historical-bar accuracy fix.**
  `market_data_system` now bounds/paginates `bar_gaps` reconciliation and retention (ignoring ≤1 µs
  watermark-drop artifacts and resuming durable history without a self-inflicted discovery gap on a
  restart), compacts `bar_state` to one row per symbol, rejects non-positive OHLC/negative volumes in
  `validate_bar`, and routes every TDengine query through a shared timeout/circuit-breaker/backoff
  with retries. `/health` stays 200 with `status: degraded` and a `history` block while store/writer
  problems exist; `/ready` is 503 during an outage and recovers; `/metrics` carries the same block;
  pending/rewound windows recover from the spool. `/klines` and `/bars` no longer fabricate
  zero-priced pre-listing synthetic candles (the source of the apparent negative/zero BTCUSDT perp
  history before the first stored bar); the terminal also filters non-positive history OHLC and caps
  an unconfigured observed-price fallback at 8 decimals. Precision is now carried by the billboard:
  `LiveContract.terms.priceDecimals`/`quantityDecimals` (projected into `MarketDataRegistration`,
  the order-system target catalog/BFF, `/info`, exchangeInfo, and resolved first by the terminal),
  so BTCUSDT perp Mark/Index render at the symbol's 2-decimal accuracy (with volume/lot accuracy
  carried alongside) instead of 18-digit wire values. Live evidence: `quickstart-marketdata`
  `matchengine-marketdata:0.0.40` `/health` `ok`, `/ready` 200 with `input_incomplete_symbols=0`,
  `lagging_symbols=0`, `max_seal_lag_ms=1500`; TDengine unavailable drill (scale TDengine 0→1)
  showed `/health` 200 degraded + `/ready` 503, then breaker closed, pending rows flushed
  (`pending_rows=0`), dropped/watermark counters 0; SQL checks found 0 non-positive bar/price rows;
  `/klines?symbol=btcusdt-perp&interval=5m&limit=500` now starts at the first real bar with 0
  zero/negative rows. Live precision rollout: control-plane `0.0.38` (operator/manager) projected
  `priceDecimals=2`/`quantityDecimals=4` into `LiveContract/perp-btcusdt-perp`, all 148 live
  `MarketDataRegistration` CRs and the `quick-orders` target ConfigMaps; order-system `0.0.42`
  reports `pricePrecision=2`/`quantityPrecision=4`/`priceDecimals=2`/`priceTick=0.01`/`quantityStep=0.0001`
  on `/fapi/v1/exchangeInfo` and `priceDecimals=5`/`quantityDecimals=2` on spot exchangeInfo/backends;
  terminal `0.0.51` rendered `Mark Price 44,759.00` / `Index Price 44,773.05` in headless Chrome after
  `/md/info` exposed the same registration precision for all 148 history symbols; marketdata
  `health=ok`, `/ready=200`, zero quarantined discovery symbols. Focused tests: `market_data_system`
  fmt/clippy/full tests (150 lib + 48 history + WS/etc), `order_system` fmt/clippy/tests (130),
  `k8s_control_plane` tests (359), terminal tests/typecheck/build. Working tree only, not committed.

- **2026-12-15 — OrbStack health sweep opened runtime resilience follow-ups (#62).** The live
  `match-quickstart` sweep found all 40 pods running and manager health `ok` (0 errors, 16 expected
  lab warnings), but exposed active degradation: historical bars stalled after TDengine
  `Query memory exhausted` (bars latest 19:08Z, GBP/USD 13:19Z; ~694k dropped events, 102 lagging
  symbols, ~4.46M `bar_gaps` rows), a symbol stuck quarantined after a transient TDengine
  feed-start failure, repeated spot ingestor `Rejected(UnknownSequence)` warnings after an earlier
  close-only incident, two `quick-orders` restarts from `/health` probe timeouts, and 38
  `index-feed` restarts on stale external quotes. Added P0 #62a and P1 #62b–#62e plus P2
  #62f–#62h to the ranked queue and Round-sized work breakdown. No application code was changed by
  the sweep.

- **2026-12-15 — UI-4 options strategy builder and IV surface (complete).** The chain-first
  options terminal gained a **Strategy & IV** workspace tab. `src/lib/optionsStrategy.ts` holds the
  pure preset/payoff/breakeven and IV-surface model: long call/put, bull call spread, bear put
  spread, straddle, strangle and iron condor use the nearest ATM strike and next wing; custom legs
  are editable and removable; `StrategyPayoffChart.tsx` renders the multi-leg expiry curve with net
  debit/credit, bounded/unbounded max profit/loss and every breakeven; each leg's **Ticket**
  action seeds the ordinary single-leg ticket (atomic combo execution/RFQ remain later work).
  `OptionsIvSurface.tsx` renders a single-expiry call/put smile or a strike × expiry wireframe for
  `All`, with calls/puts/both selection and the underlying marker, computed from the live
  `@optionMarkPrice` chain (no extra BFF/pricer poll); sentinel deep-ITM/OTM IVs below `1e-4` are
  ignored so they cannot flatten the surface. Deep links accept `tab=strategy`. Tests: the new
  `optionsStrategy.test.ts` covers preset strikes/sides, long call/bull spread/short-call payoff,
  breakevens, unlimited tails and IV grouping/filtering; terminal `npm test`, `npm run check` and
  `npm run build` pass. Live validation on the 146-target quickstart cell (local Vite and the rolled
  `matchengine-trading-terminal:0.0.42`) rendered a bull call spread and iron condor with 2/4 legs,
  live net/max/breakeven values, and the 4-expiry/20-strike wireframe; the final live bundle was
  `assets/index-BbxU0NLr.js` with no strategy/surface console errors. Working tree only; not
  committed.

- **2026-12-15 — #2 TDengine 3.3.6.13 live acceptance (complete).** Closed the four remaining
  live checks against the pinned TDengine 3.3.6.13 and fixed the deployment issues they exposed.
  `HistoryStore::ensure_schema` now scales `DURATION` down with `KEEP` (`8h` for a one-day KEEP,
  capped at `10d`) so TDengine's `KEEP >= 3 * DURATION` rule no longer rejects a short retention;
  `tdengine_shortened_keep_returns_410_and_rejects_a_longer_expectation` creates a `KEEP 3650`
  database, seeds a sixty-day `first_ts`, `ALTER DATABASE … KEEP 30`, and asserts `/klines` and
  `/bars` return `410` with `X-Bar-Retention-Days: 30` for a forty-day-old range, keeps an
  older-than-listing range `200 []`, and proves a writer expecting `KEEP 3650` refuses to start.
  A separate `tdengine_database_duration_allows_one_day_keep` live test creates a one-day KEEP
  database (the scaled `DURATION` path).
  `tdengine_duplicate_now_replaces_rows_while_audit_rows_stay_distinct` confirms a second insert at
  the same microsecond replaces the row (the reason for the audit allocator) while rapidly written
  `bar_state`/`bar_gaps`/`bar_revisions` rows remain four distinct durable rows.
  `tdengine_replica_three_schema_spans_three_dnodes` (gated by `TDENGINE_HA_URL`) creates a fresh
  `REPLICA 3`/`VGROUPS 3` database, asserts three vgroups × three replicas on three dnodes via
  `SHOW VNODES`, and writes/reads a bar; it passed against both a three-dnode Docker cluster and a
  disposable Kubernetes `tdengine-ha` namespace. `tdengine_non_utc_server_keeps_utc_interval_windows`
  (gated by `TDENGINE_TZ_URL`, run against a `TZ=Asia/Shanghai` dnode) proves `INTERVAL(24h)` returns
  one UTC-midnight window while a calendar `INTERVAL(1d)` splits at local midnight.
  `k8s_control_plane/deploy/tdengine-ha.yaml` was repaired from the live failures: set
  `TAOS_FQDN`/`TAOS_FIRST_EP` for every dnode, kept the image's default `/etc/taos` config (the old
  init container erased `taosadapter.toml` and the image entrypoint needs root for `/etc/hosts` and
  timezone), published unready headless endpoints, added the IPv4 `6041→6042` adapter bridge, and
  introduced a retrying `tdengine-ha-bootstrap` Job that creates the two follower mnodes and is
  admitted by the NetworkPolicy. Live K8s evidence: pods `3/3` at `2/2`, bootstrap Job Complete,
  `SHOW DNODES`/`SHOW MNODES` each three ready rows, Service REST reachable through the bridge.
  Verification: `TDENGINE_URL=http://127.0.0.1:16042 TDENGINE_HA_URL=http://127.0.0.1:16063
  TDENGINE_TZ_URL=http://127.0.0.1:16061 cargo test --manifest-path
  market_data_system/Cargo.toml --test history` → 43 passed; the HA and non-UTC tests also passed
  separately against their live endpoints. Docs updated in
  [`docs/HISTORICAL_BARS.md`](./docs/HISTORICAL_BARS.md), [`docs/RUNBOOK.md`](./docs/RUNBOOK.md) and
  `market_data_system/README.md`; working tree only, not committed.

- **2026-12-15 — chart price precision follows the order book tick (market-data full-path review).**
  The Rust market-data path is exact end to end: the engine wire carries 18-scale `Fixed` integers,
  JSON payloads/WS klines/`/fapi` price klines serialize canonical decimal strings, TDengine
  `bars_*`/`price_ticks` use `DECIMAL(38,18)` with `CAST(... AS VARCHAR)` reads and exact
  `to_wire`/`Fixed` arithmetic, and `/klines`/`/bars` emit exact strings. The terminal narrowed
  values to JS `Number` for Lightweight Charts but left series `priceFormat` at the library default
  (precision 2 / minMove 0.01), so the GBP/USD order book's 5-decimal tick (`0.00001`, from
  `TradingSymbol.priceTick`) painted 2-decimal chart labels. `trading_terminal/src/lib/chartPrice.ts`
  now derives `{ precision, minMove }` from `price_tick`/`price_decimals`; `Chart` uses the desk
  `SymbolConfig.price_tick` plus `/md/info` fallback and `OptionsChart` uses the contract
  `priceTick` (underlying line stays 2 decimals). `MarketDataRegistration`/`RegistrationMeta`/
  `GET /info` now carry additive mutable `price_decimals`/`price_tick` (rendered from
  `TradingSymbol`/`OptionSeries`; validation checks 0..=18/positive tick), the market-data test
  page applies the same format with observed-price fallback for static `--symbol`, and docs cover
  the wire/history precision contract. The terminal also hardened the target-phase merge against a
  null/malformed `/demo/api/target-phases` payload (found while rolling the new bundle). Tests:
  terminal `chartPrice.test.ts` + `npm test`/`tsc`/`build`; market_data_system fmt/clippy/tests
  (including `/info` precision metadata and validation); k8s_control_plane fmt/clippy/`--locked`
  tests (registration render assertions); `scripts/check-docs.py` and `git diff --check`. Live
  quickstart rolled `quick-terminal` to `matchengine-trading-terminal:0.0.39`; the GBP/USD canvas
  price-axis labels capture `1.25000`/`1.25200`/`1.25400` (5 decimals, matching the order book's
  `0.00001` tick) instead of the old 2-decimal labels.

- **2026-12-15 — one precision contract for every trading-symbol display (order-book size fix).**
  The GBP/USD ladder showed `3.9699999999999998` because `OrderBook.aggregate` and
  `withCumulative` converted feed strings through `Number`; spread/mid and the tape, orders,
  positions and perp stats also hardcoded 2/4/6/8 decimals. `trading_terminal/src/lib/symbolFormat.ts`
  now derives price (`price_tick`/`price_decimals`, observed-digit fallback for static symbols),
  base quantity (`base_lot`/base asset decimals) and quote decimals from the desk `SymbolConfig`
  or `/md/info`; `decimal.ts` adds exact signed add/subtract, midpoint, step floor/round and
  fixed-decimal rendering over `BigInt`. The order book aggregates and sums exactly, renders
  prices at tick precision and sizes/totals at lot precision; Header, Trades, OrdersPanel
  (orders/stops/conditionals/fills/positions/TP-SL), Ticket quote totals and WalletPage positions
  use the same helpers, and the option chain premiums/strikes, ticket mark/last/quotes, book/tape
  and bottom positions/orders/settlements/transfers use `displayForOptionContract(contract)`
  (price tick, contract qty step, USD quote decimals) instead of hardcoded 2/4 decimals.
  `MarketDataRegistration`/`RegistrationMeta`/`GET /info` add additive mutable
  `quantity_decimals`/`quantity_step` (rendered from `TradingSymbol.baseLot`/`OptionSeries.qtyStep`,
  validated 0..=18/positive); the market-data test page formats book/BBO/tape from the same
  metadata with observed-digit fallback and exact spread/mid arithmetic. Tests: terminal
  `symbolFormat.test.ts` (`formatQuantity("3.9699999999999998","0.01") === "3.97"`, 5-decimal
  price/bucket/mid cases including the odd-sum midpoint `midDecimalStrings("1.25272","1.25473")`,
  contract `0.0001` tick and `1` qty step) plus `npm test`/`tsc`/`build`; market_data_system
  fmt/clippy/tests (discovery validation and `/info` metadata); k8s_control_plane fmt/clippy/tests
  (registration render assertions); `scripts/check-docs.py` and `git diff --check`. Live
  quickstart rolled `quick-terminal` to `matchengine-trading-terminal:0.0.45` (bundle
  `assets/index-CAOfuX7k.js`): the GBP/USD book renders 5-decimal prices (`1.25657`/`1.25268`),
  2-decimal sizes and cumulative totals, spread `0.00201` and mid `1.25369` (the first live check
  caught an odd-sum midpoint bug that was fixed), the tape shows 5-decimal prices and
  2-decimal trimmed quantities with no `999999` artifacts, the `0.01` precision selector
  aggregates exact size sums, and the options page renders contract-precision 2-decimal
  premiums/mark/strikes (`45.15`/`1.45`/`590.00`) with no console errors. Working tree only, not
  committed.

- **2026-12-15 — historical engine-sequence resolution during perp fill ingestion (close-only
  race fix).** Fast amends plus simulator fills hit `UnknownSequence` → `target_closed`: the
  dispatcher committed `BindPerpOrder` for the amended sequence and `bind_order` removed the old
  sequence from `sequence_orders` before the ingestor consumed an earlier fill on that old
  sequence; `ApplyPerpEvents`/`ApplyPerpPostings` then rejected the page and the ingestor latched
  the target close-only after the 5 s grace. `PerpState::resolve_sequence` now resolves current
  sequences first and falls back to the retained replicated `RouterBinding` log (1,000,000 entries
  vs the default 262,144-event engine window), and event/posting ingestion uses it for fills,
  lifecycle and amend lookups. `record_binding` skips duplicate identical bindings, `bind_order`
  preserves `PartiallyFilled`, and late fills that resolve to an order the dispatcher already
  settled (e.g. `CancelPerpOrder` from a cancel/order-not-found response) apply volume/position
  without reopening it, re-index `terminal_orders`, skip the already-released reduce-only
  reservation, and become `Filled` if they complete it; lifecycle events for terminal/pruned
  orders are idempotent no-ops and the `Amended` event on a terminal order still records the new
  sequence binding. `CancelPerpIntent` after an acknowledged amend no longer confirms the new
  terms early (which could lose a fill ordered before the `Amended` event); it keeps
  `pending_amend`, and the dispatcher cancel request uses `pending_amend.new_price` with the
  bound sequence until the ingestor's `Amended` event confirms. `ApplyPerpEvents` unbound-retry
  behavior is unchanged for genuinely unknown sequences. Wire/snapshot versions are unchanged
  (no new snapshot fields). Tests: new state regressions
  `fill_on_superseded_sequence_applies_before_amend_confirms`,
  `cross_cell_postings_resolve_a_superseded_sequence`,
  `late_fills_after_an_early_cancel_settlement_apply_without_reopening`, updated
  `cancel_supersedes_a_dispatched_amend_until_the_amended_event_confirms`, plus the dispatcher
  `a_cancel_request_uses_the_pending_amended_price`; perp_ledger fmt/clippy, full lib+integration
  suite (146 lib tests + perp_pipeline/e2e/HA/router/status) and order_system full suite pass.
  Live quickstart rolled the perp-ledger StatefulSet plus dispatcher/ingestor/bridge (CR image
  update) and the static mark/funding/liquidator Deployments to `matchengine-perp-ledger:0.0.36`;
  the ingestor resumed from cursor `38119:0`, target 1 remains `close_only: false` under continued
  live amends/fills, and no `UnknownSequence`/close-only transition appears after the roll.
  Working tree only, not committed.

- **2026-12-15 — terminal Fills & events not updating (perp binding JSON panic).** The desktop
  terminal's Fills & events panel stayed frozen for user 1/user 2 while trades were visible on the
  public tape. Root cause: the order-system private event hub resolves each engine sequence to its
  order owner via `PerpEnforcement::order_for_sequence`, which falls back to the replicated
  `binding:<target>:<sequence>` read key for superseded/terminal sequences; `perp_ledger`'s JSON
  Read handler serialized `RouterBinding` through `serde_json::json!` with a full-width `u128`
  `order_id`, which panics with `number out of range` (resetting the stream), and `stream_order`
  swallowed the error. The `binding`, `bindings` and `bindings_page` read keys now return JSON-safe
  `RouterBindingView`/`BindingPageView` records with `order_id` as a decimal string, `outbox` uses
  `OutboxRecordView`, and `PerpLedgerClient::binding`/`bindings_since`/`binding_page` decode the
  views back to `u128`; the BFF also retries a perp sequence lookup briefly so an engine event that
  becomes visible just before `BindPerpOrder` commits still resolves its owner. Fills & events and
  normalized order/account pushes now reach both maker and taker users, and fresh sockets hydrate
  recent user events. Tests: `perp_e2e` asserts stringified binding/outbox reads and client
  round-trips; `perp_ledger` full tests (146 lib + integration), `order_system` full tests, fmt and
  clippy pass. Working tree only, not committed.

- **2026-12-15 — trader and technical-operator review follow-ups opened (#60/#61).** Two live review
  documents were produced: [`docs/TRADING_TERMINAL_REVIEW.md`](./docs/TRADING_TERMINAL_REVIEW.md)
  (20 `TERM-*` findings covering spot gate/phase, options `stale_risk`, user-switch/pending-order/
  ticket state races, wallet spot balances, fills history, notifications, perp/options UX, layout
  and accessibility) and
  [`docs/CONTROL_PLANE_OPERATOR_REVIEW.md`](./docs/CONTROL_PLANE_OPERATOR_REVIEW.md) (18 `OPS-*`
  findings covering auth/RBAC/TLS, simulated leader/console targets, console proxy URL rewrite,
  reserved supervisor shard materialization/PVC cleanup, market-data quarantine visibility,
  durable audit, backup/DR visibility, destructive guards, live plan/diff, GUI lifecycle
  completeness, API/error/concurrency and accessibility). Every finding is mapped into #60/#61 in
  the Round-sized work breakdown and ranked in the authoritative queue; the review docs are kept
  as the evidence/repro reference, and no application code was changed by the reviews. The
  review subagents' temporary live test resources/transfers were cleaned up.

- **2026-12-15 — options ledger audit #58 complete (#58g/#58h).** `positions_page` and
  `positions_by_contract` now return `OptionPositionPage`: page-level `contracts` and `marks` maps
  plus flat `Position` rows, so a 512-row risk page clones each contract spec once rather than per
  row; the risk-close worker, `OptionLedgerClient`, status console/JS and tests are migrated
  (`OptionPositionView` remains for single-position and user-state/overview reads). Removed the
  unused `OptionPositionRisk`, `api.rs` decode helpers, `dispatch.rs::target_map`,
  `ingest.rs::parse_target` and worker target `live_revision` field; serialized fields stay.
  Options ledger fmt/clippy/full locked test suite (85 lib + integration) and order_system tests
  pass. Working tree only, not committed.

- **2026-12-15 — terminal desk state is event-driven (no regular or per-event REST state poll) and
  ledger UI terms hidden.** Removed the `/demo/api/state` 30 s reconcile, disconnected 5 s fallback
  and per-event debounced snapshot reader from `useDesk`; the state snapshot is now fetched only on
  mount/target change, after own writes and on a real private-socket reconnect (initial-load failure
  uses bounded exponential retry until first state). `patchDeskStateOrder` patches normalized
  order/account frames locally and keeps a resting order on a rejected amend/cancel. The 5 s
  `target-phases` refresh is now options-view-only, so spot/perp tabs make no periodic state or
  phase REST requests while the public/private WebSockets drive books, trades, orders, fills and
  balances. Removed user-visible ledger-service terminology from the terminal (BFF-only UI) and
  removed direct ledger-console ingress links from the manager UI so consoles are reached only
  through the manager proxy. Verified live on quickstart `quick-terminal`
  `matchengine-trading-terminal:0.0.48`: one initial `/demo/api/state` pair (mount/target setup),
  zero further state or target-phase requests over 10 s of active perp trades/amends, no visible
  ledger terms, and Fills & events updating. Terminal tests/tsc/build and k8s-control-plane tests/
  clippy/fmt pass. Working tree only, not committed.

- **2026-12-15 — spot and options ledger amend/fill/cancel race audit and fixes.** The same
  `UnknownSequence` → `target_closed` race found in the perpetual ledger existed in both spot and
  options ledgers: the dispatcher/BFF confirmed and bound an amended sequence from the engine write
  response before the ingestor applied an earlier fill on the old sequence, and spot
  `settle_fill` also rejected fills while `AmendPending`. Spot: appended
  `LedgerCommand::AckAmendDispatch` (wire envelope still 6, snapshot still 7) so an accepted amend
  only closes the outbox record; the ordered engine `Amended` event confirms the pending terms and
  binds the new sequence, while a fill ordered earlier settles against the old terms. `ConfirmAmend`
  reconciles the actual hold to the amended target (including a top-up after a pre-amend fill
  consumed part of the old hold) and sets `volume = filled_volume + new_volume`; a cancel leaves a
  dispatched/claimed pending amend in place (only an undispatched amend is rejected and its delta
  released), and the dispatcher defers the cancel until the `Amended` event confirms the new
  identity; fills no longer fail with `amend_pending`. The inline BFF spot amend now submits only
  `AckAmendDispatch` and waits for the ingestor's confirmation. Options: dispatcher amend success
  only appends the existing `AckAmendDispatch` (no `BindOptionOrder`/early confirm), so the old
  sequence remains in the derived `sequence_orders` index across snapshot rebuilds until the
  ingestor's `Amended` event confirms `volume = filled_volume + new_volume`, reconciles the hold and
  binds the new sequence; `AmendOptionIntent` treats `new_volume` as new open volume and accepts a
  value below `filled_volume`; cancels wait while an amend may be dispatched (an unclaimed one is
  rejected first); late fills after an early dispatcher `CancelOptionOrder` no longer reopen a
  cancelled order or double-decrement reduce-only reservations, and short margin falls back to
  available collateral when the dispatcher already released the hold. Tests: spot state/ingest/
  dispatcher regressions (`fill_during_pending_amend_applies_old_terms`,
  `fill_during_pending_amend_ingests_old_terms_and_advances`,
  `fill_before_amend_event_settles_old_terms_then_rebinds_after_ack`,
  `same_sequence_amend_with_earlier_fill_keeps_new_open_volume`,
  `cancel_after_dispatched_amend_waits_for_amended_event_then_cancels_new_identity`), options state
  regressions (`amend_with_partial_fill_before_event_keeps_new_open_volume`,
  `late_fill_after_early_cancel_settlement_does_not_resurrect_and_takes_margin`,
  `cancel_waits_for_amended_event_then_terminates_the_new_sequence`,
  `cancel_before_amend_dispatch_releases_delta_and_queues_cancel`,
  `snapshot_preserves_old_sequence_until_the_amended_event_confirms`) plus the order-system
  ledger-order-entry test now runs a real ingestor. `ledger`, `options_ledger` and `order_system`
  full suites, fmt and clippy pass. Spot's appended command variant needs workers off, every voter
  upgraded, then workers started; options has no wire/snapshot change. Working tree only, not
  committed.

- **2026-12-15 — per-cell read budgets and bounded perp read pages (#46g P2 complete).**
  `perp_ledger/src/read_budget.rs` adds a per-cell weighted read admission budget: every read RPC
  (`GetAccount`/`GetUserState`/`GetOrder`/`GetOrderBySequence`/`GetCursor`/`Read`/`PendingOutbox`
  and each `AwaitPending` preview scan) acquires a permit charged by its bounded page (`1 +
  ceil(limit / 64)` units, point reads 1) against `--max-inflight-reads` (default 256),
  `--max-inflight-read-units` (default 4096) and `--read-units-per-sec` (default 100000; each 0
  disables rejection), returning `RESOURCE_EXHAUSTED` with `retry-after-ms` over budget. The
  status listener exposes `perp_read_budget_{requests_limit,units_limit,units_per_sec,
  inflight_reads,peak_reads,inflight_units,peak_units,window_units,admitted,rejected}` and the
  console summary includes the snapshot; the order-system BFF maps exhaustion to `429
  perp_read_budget`; `PerpLedgerService.spec.readBudget` renders the three flags and
  `PerpLedgerReadBudgetSaturated` alerts on sustained rejects. Read pages were made budgeted:
  `bindings_page` binary-seeks the retained binding log, `triggerable` falls back to a lazy
  bounded trigger-key page when a mark crosses more than the exact scan allowance, bridge
  complete/failed/all pages merge creation-ordered derived indexes, and console position/order
  pages read the derived `(user, instrument)` and `(created_seq, order_id)` indexes; derived
  indexes validate and rebuild on snapshot load. Tests: read-budget unit tests (request/unit/rate
  limits, permit release, zero limits), `tests/status.rs` integration (point read admitted,
  4096-row page and aggregate read rejected with `RESOURCE_EXHAUSTED`, `/metrics` + console
  summary counters), state bounded-page/reload and 520-crossed-conditional tests, and
  `cargo bench --bench read_budget`. Full perp fmt/clippy/test and control-plane/order-system
  checks pass.

- **2026-12-15 — #18a local soak source/read-deadline and #18b B7/B8 follow-ups (complete).**
  `ws_soak` local mode now seeds a valid depth snapshot and emits every subscribed public stream
  kind (`bookTicker`, `trade`, `depth@100ms`, `kline_1s`) instead of BBO only, with `--payload
  mixed|bookTicker|trade|kline|depth-update|depth-snapshot|combined`, `--snapshot-levels`,
  `--slow-fraction`, `--slow-pause-ms` and `--read-deadline-ms`. The producer runs until shutdown
  (no source-ended stalls), client loops use a periodic read wake-up, the `slow` phase injects
  pauses only in that phase, records close `1013` correctly and reconnects closed clients for a
  resync snapshot, and local `--payload combined` drives `/stream?streams=...`. The soak wrapper
  exposes the matching environment switches and validates local `source_losses`/decode/identity/
  stream-mismatch counters. Evidence: local 64×16 mixed five-phase run (`steady 344,209` frames,
  all four kinds delivered, zero errors/gaps/source losses; slow 16×`1013`; reconnect 64);
  4,096 × 4 mixed aggregate 702,258 frames at 200/s with 16,384 subscriptions, zero rejects/
  errors/gaps/`1013`, max frame 12,289 B; B7 4,096 × 4 200-level depth snapshots 99,646 frames
  (combined 99,153 frames, max 12,329 B) with zero errors/gaps/`1013`; B8 32 × 4 slow depth
  consumers at 64 KiB cap → 8 `1013` closes (all slow clients), 8 reconnects with fresh
  snapshots, healthy peers contiguous and zero errors. Recorded in
  [`PERFORMANCE.md`](./docs/PERFORMANCE.md#local-soak-and-18b-large-frameslow-consumer-follow-ups-18a-2026-12-15)
  and `MARKET_DATA_SOAK_DESIGN.md` §5.1. Verification: `market_data_system` fmt, Clippy,
  `cargo test` (41 WebSocket tests) and the release `ws_soak` runs above.
- **2026-12-15 — options rejected-event orphan fix (live quickstart).** An options order could stay
  resting in the engine while the ledger marked it terminal and released its hold. The engine's
  rejected amend event (`amend_would_cross`, seen live on sequence 194 for `QQQ-261216-625-C`)
  carries the existing resting sequence while leaving the original order live; the ingestor's
  `ApplyOptionEvents` `Rejected` branch terminated that order as `Rejected` (and skipped the user
  event only if terminal), while the dispatcher's `RejectAmend` is the correct settlement. This
  left 82 owner-1 resting engine orders across 45 live targets in the engine books with
  `open orders 0` in the options table (ledger holds 0). The ingestor now skips `Rejected` events (place rejections are
  handled by `RejectOptionOrder`, cancel misses by `CancelOptionOrder`, amend rejections by
  `RejectAmend`); `emit_command_events` does not emit an order-change event for them.
  `options-cli cancel-engine-order` cancels an orphan order over gRPC for `httpWrites: false`
  recovery. Regression tests: `options_pipeline` drives a real engine through a clean reprice then
  a crossing amend rejection and asserts the order stays `Open` at its confirmed price with its
  hold intact; `state::rejected_event_does_not_terminate_the_resting_order` covers the ledger
  event path. Live stale engine orders were cancelled after rolling the fixed options-ledger image.
- **2026-12-15 — #53f Billboard consumer consistency (complete).** Closed the six consumer gaps
  from `docs/options/OPTIONS_LEDGER_AUDIT.md`: (1) options `MarketDataRegistration.spec.family` is
  now the expiry-scoped `option_family` (`QQQ-261225`), matching `LiveContract` and target files;
  (2) `billboard.rs::spot_feed` passes the deployment slot to `contract_feed`, so nonzero
  supervisor slots name the right per-slot NATS prefix/stream base; (3) `render.rs` populates
  `engineMembers` for supervisor options BFF targets from the shard replicas and pod-headless slot
  addresses, matching `LiveContract.engine.members`; (4) the BFF and terminal share the risk-phase
  set (`""`, `trading`, `listed`, `ready`, `feed_pending`) via `riskPhaseAllowed`, and the new
  compact `GET /demo/api/target-phases` route is polled every 5 s by `useDesk` while the options
  view keeps the desk poll suspended (pure `mergeTargetPhases` updates only
  `phase`/`chain_revision`/`group` and keeps the chain snapshot); (5) `status.history_ready`,
  `status.risk`, `status.ledger_applied_seq` and spot/perp `spec.ledger` are documented as
  explicitly reserved in `model.rs` and `docs/CONTRACT_BILLBOARD.md`, with no direct `LiveContract`
  watcher; (6) `contract_hash` is the projection's terms-change gate in
  `billboard.rs::spec_changed`, while non-term metadata still patches the spec. Tests:
  `k8s_control_plane` quickstart adds expiry-scoped registration, supervisor slot feed,
  supervisor `engineMembers` and terms/placement hash-gate cases; `billboard::tests` pins
  `option_family`; `order_system` covers compact target phases serialization; terminal
  `options.test.ts`/`targetPhases.test.ts` cover the phase set and merge. Verification:
  `k8s_control_plane` fmt/clippy/`cargo test --locked`, `order_system` fmt/clippy/
  `cargo test --locked`, terminal `npm run check`/`npm test`/`npm run build`,
  `scripts/check-docs.py` and `git diff --check`.
- **2026-12-15 — #59 terminal private push and bandwidth (complete), plus cancel supersedes pending
  amend.** Desk and options private sockets share a per-user/global admission limiter with explicit
  `429`/`503` rejection and slow-consumer `1013`; `AssetHub` backoff is adaptive (1→5 s) and wakes
  on match events with `/metrics` gauges; `/demo/api/private/events` shares `EventHub` with tail
  start, `next_after` burst draining and trim resync; 1,000-socket tests cover one watcher/poll per
  target or account with no lost/duplicate burst events. Options private first paint is capped at
  50 recent orders with REST history loaded lazily and a 4,096-byte `OVERVIEW_PATCH` regression test;
  normal dispatch reads use per-contract `GetUserState` + batched `GetOrders` with overview fallback
  only on gap. The match-event watcher emits Binance `executionReport` / `ORDER_TRADE_UPDATE` and
  `ACCOUNT_UPDATE` frames per subscribed user, and the terminal patches orders/positions without a
  `/demo/api/state` read for patched fills/cancels. Perp ledger `cancel_intent` now confirms a
  dispatched pending amend or retires an undispatched one before queueing cancel (spot does the same
  by rejecting the pending amend and releasing its delta), fixing the `cancel <seq>: amend_pending`
  dead-end; perp ledger status console serializes order ids as strings too. Tests: order_system 124,
  perp_ledger 134 lib, ledger 76 lib, options_ledger 78 lib; terminal check/test/build; fmt and
  clippy clean.
- **2026-12-14 — #23 market-data multi-instance parity and `/metrics` runbook (complete).** Added
  `market_data_system/tests/parity.rs`: two service instances receive the same deterministic
  channel frames and must emit identical `trade`, `bookTicker`, `depthSnapshot`, `depthUpdate` and
  `kline` payloads. The test also compares the stable per-symbol `/metrics` fields (`ready`,
  `snapshot_seen`, `source_ready`, `source_generation`, `last_ts_ms`, `event_watermark_ms`,
  `streams`, `subscribers`). `market_data_system/README.md` now documents the `/health` vs `/ready`
  distinction, a jq replica-diff procedure, the per-instance counters that must not be compared,
  and the recovery/diagnosis signals (`source_generation`, gaps/resyncs, gated frames, slow
  consumers, history lag). `docs/MARKET_DATA_PLAN.md` marks U14/FP-X1 complete and records the
  test. No service behavior changed.


- **2026-12-14 — #39b clearing-tier HPA drill (complete).** Added `scripts/ledger-hpa-drill.sh`,
  which raises `LedgerService.spec.workers.ingestorMaxReplicas`, burns CPU in the active ingestor,
  waits for the CPU HPA to scale, verifies exactly one Lease holder and `lease_held=false`
  standbys, runs a spot-sim load plus a deterministic maker/taker cross, checks the ledger cursor
  catches the engine tail, asserts every asset still sums to zero, and restores the original max.
  Live quickstart evidence: ingestor replicas 1 → 3 under CPU load; Lease stayed on one pod with
  two standbys; engine tail advanced 14968:0 → 14996:0; ledger cursor followed; ledger seq
  377534 → 378045; three asset sums stayed zero; `ingestorMaxReplicas` restored 3 → 1 and the HPA
  returned to one replica. The script was syntax-checked and run end-to-end against
  `match-quickstart`; no engine/ledger code changed.


- **2026-12-14 — #47 D4 discovery registry HA (complete).** The remaining discovery slice is
  landed:
  - **JetStream KV registry** for bare metal/non-Kubernetes: `--discovery-nats-kv-url`,
    `--discovery-nats-kv-bucket` and `--discovery-nats-kv-replicas` watch a durable bucket keyed
    `<cell>.<symbol>`. The service reloads every key on reconnect and watches from the captured
    stream revision, coalesces a full-set reconcile for 100 ms, and keeps publishing the existing
    NATS status subject. `market-data-register --nats-url … --nats-kv-bucket …` writes/deletes the
    same key and runs the per-replica gate. The KV mode is exclusive with file/Kubernetes sets.
  - **Generic feed gate quorum**: the operator now probes every `MarketDataService` pod and
    aggregates per-symbol readiness with `discovery.readyQuorum`; static and spot/perp-discovered
    symbols use the same distinct-replica count instead of one Service endpoint. Metrics are summed
    across replicas and the oldest frame age is reported.
  - **Restart/lease soak**: `--history-lease-endpoint` (with token/CA overrides) enables
    out-of-cluster/mock Lease testing. `discovery_multi_replica_restart_hands_over_the_history_lease`
    starts two discovery replicas, proves A holds the per-symbol writer Lease, shuts A down and
    proves B takes over and writes the next bar. The manual
    `multi_replica_discovery_restart_soak` keeps 100 discovered symbols live on replica A while a
    second replica restarts three times; the 1,000-symbol add/remove soak remains.
  - `tests/discovery.rs::nats_kv_registry_restart_and_retire` (manual, `NATS_URL`) writes a key,
    restarts the service, proves the key reloads, deletes it and proves retirement. Live three-pod
    NATS evidence: the KV stream was R3, the service became ready from the live GBP/USD feed, a
    restart reloaded the key, and a KV delete retired the symbol. Tests:
    `market_data_system` fmt/clippy/full suite (including the lease handover), `k8s_control_plane`
    fmt/clippy/`cargo test --locked` (including the generic per-pod feed-gate tests), and the
    manual 100-symbol/three-restart soak.

- **2026-12-14 — #8 multi-node NATS (complete).** `k8s_control_plane/deploy/nats.yaml` and the
  quickstart profile now run a three-pod NATS StatefulSet: a headless route Service, per-pod 1 Gi
  PVCs, JetStream with a shared domain, routes to `nats-0/1/2`, a `minAvailable: 2` PDB, a startup
  DNS gate and startup/readiness/liveness probes. The `nats` ClusterIP stays the client endpoint, so engines, market
  data and the BFF reconnect across a pod loss. `scripts/nats-ha-drill.sh` (with
  `scripts/nats_ha_probe.py`, a dependency-free NATS protocol probe) creates an R3 stream, retains
  a message, deletes the pod hosting the stream leader, waits for the replacement and verifies the
  message plus Core publish/subscribe through a surviving witness. Live quickstart evidence:
  3/3 ready with zero restarts, and the drill passed against the live cluster
  (`stream leader nats-2 -> nats-0` after pod deletion). Deleting every original NATS pod in
  sequence kept `quickstart-marketdata` Ready for all symbols; its `source_generation` advanced
  (9 -> 10) and `snapshot_seen`/`ready` stayed true. The operator acceptance `nats` phase now
  requires three NATS replicas, restarts every original NATS pod once and re-checks market-data
  readiness and snapshot recovery. TLS/credentials/NKey remain #1a; an external load balancer or
  multi-address client URL is deployment plumbing, not a lab requirement. Tests: the
  `k8s_control_plane` quickstart manifest assertions, fmt/clippy/`cargo test --locked`, and
  `scripts/check-docs.py`.

- **2026-12-14 — options shard names use `<target>-<expiry-date>`.** `per_expiry_shard_name` no
  longer inserts the underlying between the placement target and the expiry suffix. Generated
  date shards are `quick-options-261214` (the same convention as the legacy and static chain)
  instead of `quick-options-qqq-261214`; `placement.templateShard` still names the clone template,
  and existing date shards are reused by name. Updated the quickstart `SymbolShard`/`shardRef`
  names to `quick-options-261225`, the unit/quickstart tests, and the README/README_CN/options
  docs. The namespace is empty, so the catalog name change needs no workload migration.
  A clean quickstart deploy also exposed the live-index anchor bootstrap cycle: the pricer is
  created by the same `OptionLedgerService` render, but its missing mark used to mark the service
  Failed before the render could create the pricer. The operator now defers chain materialization
  with a warning and retries on the next reconcile, so the base ledger/pricer render first. The
  clean deploy still does not reach `OptionLedgerService Ready`: the engine reports
  `snapshots` incrementing while `frames` stays `0` (`/read marketdata_status` on the leader), so
  the market-data service never advances `source_ready` and the chain stays `Progressing`. The
  terminal (`http://127.0.0.1:8080`) and control plane (`http://127.0.0.1:8099`) are reachable;
  the NATS snapshot/frame processor path needs a follow-up.

- **2026-12-14 — #21 documentation synchronization and generated-doc gate.** Reconciled the CRD
  count to **17 manifests** (15 desired-state kinds + operator-written `LiveContract` +
  auxiliary `MarketDataRegistration`) across `README.md`/`README_CN.md`, `AGENTS.md`,
  the control-plane docs and both runbooks; corrected the stateless `OrderSystem` layout
  (one Deployment/Service/PDB/HPA, per-shard aliases are capacity metadata), the typed `503`
  leader redirect and shared `client_order_id`/`client_request_id` dedupe, the TDengine
  PVC/schema/finality text, the Prometheus `--web.enable-lifecycle` flag, wire v7/snapshot v11
  and the `MARKET_DATA_PLAN` U7/U16 status and version drift. Added `scripts/check-docs.py` to
  the CI `check` job: it derives CRD totals/kinds, engine/spot/perp/options wire and snapshot
  versions, the EN/CN version badges and the Actix BFF route list, and fails when the docs drift
  from them; the paired `README_CN.md`/runbook statements and BFF target metadata (`phase`,
  `chain_revision`, `group`) are covered as well. The live `lab-s5` rollout then exposed a
  `feed_pending`/close-only confusion in the BFF phase gate: a target whose market-data feed is
  idle but whose engine/ledger are live was rejected with `options_contract_not_trading`. The gate
  now blocks only the risk-terminal phases (`close_only`/`settling`/`expired`/`settled`/
  `delisted`), with a regression test; the `lab-s5b` order-system image was rolled and a live
  1-contract buy/cancel smoke passed. The quickstart cell now runs `lab-s5` for the
  manager/operator, market-data, options-ledger/worker/pricer and terminal images, and `lab-s5b`
  for the order BFF.

- **2026-12-14 — #54-S5 live multi-expiry rotation, failure and rollback drills.** Added
  `scripts/options-expiry-rotation-drills.sh` and ran it against the live quickstart cell. The
  invalid-rotation phase set strike spacing to `0`, raised `liveExpiries`, proved the manager plan
  reported `invalid_strike_spacing`, left the chain at 4 expiries, kept every existing expiry
  ready and 18 pre-existing pods at their UID/restart count, then restored the spec. The add phase
  raised `liveExpiries` 3 -> 4, materialized `qqq-261217` (42 contracts, shard
  `quick-options-qqq-261217`), reached 42/42 ready, grew the BFF target catalog 4 -> 5 expiries and
  kept all pre-existing pods un-restarted. The rollback phase removed the added date's bindings and
  generated CRs/shard (`qqq-261217`), restored `liveExpiries` to 3, returned the chain and BFF to
  4 expiries, removed the date's pods and kept the existing dates ready. The repeated
  add/rollback cycles also exercised a retired-discovery edge: rapidly removing and re-adding the
  same date IDs required a market-data restart to clear the stale retired identity before the final
  clean run. The combined `all` phase (`failure -> add -> rollback -> status`) then passed live:
  42/42 for the new date, 4 -> 5 -> 4 BFF expiries, zero pre-existing pod restarts and all existing
  dates ready at the end. Checks: shell syntax, `git diff --check` and the pin gate pass.
- **2026-12-14 — #54-S4 options family-shard readiness/add/remove/roll drills.** Added
  `scripts/options-supervisor-drills.sh` and ran it against the live quickstart 3-pod
  `quick-options-261214` family shard (42 contracts per pod). Readiness verified two sample
  contracts with one child per pod, 3/3 reachable voters, a leader and a ready `LiveContract`.
  The add phase created a temporary contract (`qqq-261214-999-c`, slot 42), proved the child
  started on all three pods, its group elected/held 3/3 voters, the existing contracts stayed
  quorate and the BFF target file hot-added it. Remove/drain proved the child disappeared from all
  pods, the process count returned 43 -> 42, the BFF target dropped it and existing contracts
  stayed ready. The roll phase replaced pods 2, 1 and 0 in turn; every sample kept a leader and
  >=2 reachable voters while the victim was down, then returned to 3/3 and ready before the next
  pod. The drill exposed a real bug: removing a discovered symbol stopped its feed task and the
  critical-task guard failed the whole market-data process (the add had restarted the service and
  made every symbol `feed_pending` for ~10 minutes). `TaskGuard::disarm` now marks a per-symbol
  stop as a controlled drain, so a contract add/remove no longer restarts market data; the live
  rerun passed with `restartCount=0`. The lab quickstart `MarketDataService` was temporarily
  pointed at the local `matchengine-marketdata:s4tasks2` image for the rerun. Checks:
  `scripts/options-supervisor-drills.sh add|remove|roll` all passed live; market-data task/feed
  tests plus fmt/clippy.
- **2026-12-14 — #53d settlement, close-only gates, tombstones and revision recovery.** The options
  ledger console summary now exposes its immutable `ExpirySettlement` records; the operator parses
  them into `LiveContract.status.settlement` (price, timestamp, epoch, parsed source labels, quorum
  bps, evidence and ledger sequence). Once a settlement or tombstone exists the projection keeps
  the first record and reports a settlement mismatch instead of replacing it. Delisted contracts
  carry `status.tombstone` with the listing retention window; orphaned read models are tombstoned
  and deleted after that window, leaving ledger settlement history untouched. `amend_intent` now
  applies the same close-only/settling and last-trade gate as a new placement, and the BFF rejects
  non-reduce-only placements from a close-only target before the ledger call. Market-data discovery
  ignores a lower chain revision or a phase regression at the same revision; the BFF, dispatcher and
  ingestor reject a reverted `catalogRevision`. Checks: k8s-control-plane (353 tests), market-data
  (141 lib + suites), options-ledger (71 tests), order-system (115 tests) fmt/clippy/full test
  passes, plus the terminal typecheck/build from the #53c slice.
- **2026-12-14 — #53c group/chain revision and phase projection.** `OptionChainExpiry` now carries
  a per-family `revision` that increments only when that family's contract set, readiness or phase
  changes; `LiveContract.status.group` duplicates the compact family projection (phase, close-only,
  revision, contract/ready counts) on each option contract. The reloadable `<cell>-targets` and
  `<system>-options-targets` files add a `groups` array and per-target `group`/phase/revision, and
  the dispatcher skips a reload when only the annotation changed. Market-data registrations now
  carry `chain_revision` and the LiveContract phase; `phase`/`chain_revision` are mutable within a
  generation, so a ledger close-only/settling transition re-announces without a retire or feed
  restart and reaches `!optionSymbol`, `/discovery/status` and `/info`. The BFF forwards phase/group/
  revision to the terminal; the chain snapshot re-seeds only when the family revision or structure
  changes, and a close-only/settling banner disables new risk while reduce-only stays available.
  Checks: k8s-control-plane, market-data, options-ledger and order-system fmt/clippy/full tests;
  terminal typecheck/tests.
- **2026-12-14 — #13d Aeron idle watchdog without restart loops.** The source now tracks a 15 s
  activity deadline (`IdleWatchdog`): the first stall sends one `source_stalled` signal and rebuilds
  the subscription/media driver once; if no frame arrives after that attempt, it logs a single
  "still stalled" warning and stops restarting. Any received frame resets the episode, so a later
  stall is eligible for one new restart. The stalled signal enters the #13c generation gate and
  requests a snapshot; `/metrics` exposes `source_watchdog_trips`. New unit tests pin one restart per
  episode and no restart before a frame. Checks: market-data fmt, Clippy and all tests, plus the
  Aeron-feature watchdog tests.

- **2026-12-14 — #13c readiness-gated market-data generations.** `SharedState` now carries a
  `source_generation` and `source_ready`; readiness requires a snapshot for the current generation.
  A transport loss/restart, source `Reconnect`, decode/loss signal, `GAP`, or newer engine Raft
  epoch invalidates the generation and holds every non-snapshot frame (trades, BBO, bars,
  heartbeats/status) until a snapshot covers the observed frontier. Held frames still advance the
  frontier, so a delayed pre-loss snapshot is rejected; a RESET snapshot from a newer epoch clears
  the old sequence boundary, while a same-epoch RESET from before a loss remains bound by it.
  Frames from an older engine epoch are discarded. A benign `Reconnected` after a successful
  resync is liveness-only (the preceding `Reconnect` owns invalidation) and does not re-gate
  history. `/discovery/status` exposes `source_generation`/`source_ready` and `/metrics` adds
  `source_generations`/`source_gated_frames`/`source_stale_frames`. New feed tests cover startup
  gating, reconnect gating, old-epoch drops and fresh RESET acceptance; the history/WS harnesses
  now start each synthetic source with a generation snapshot. Checks: market-data fmt, Clippy and
  all tests (138 lib, 37 history, 41 WS, discovery/status/other suites) pass.

- **2026-12-14 — #14a manager request correlation IDs.** The manager middleware accepts a
  bounded `X-Request-ID` (or `X-Correlation-ID`), generates a `req-<32 hex>` ID when absent or
  malformed, inserts it into the inbound headers so the engine/ledger console proxies forward it,
  and echoes it on every response including 4xx/5xx and the cross-origin 403. Structured
  `manager request` logs carry request ID, method, path, status and latency; health-success logs
  stay at debug. `ApiError` envelopes include `requestId`; audit entries store `requestId`
  (`system` outside an HTTP request) and the GUI shows a short ID on each audit row and appends the
  ID to error toasts. Live check: a 400 `backup_status_query` returned `x-request-id:
  trace-curl-1` and `"requestId":"trace-curl-1"`; an ID-less health request returned a generated
  `req-…`. Checks: control-plane clippy, 351 lib tests and the integration suites pass.

- **2026-12-13 — #7a supply-chain pins, advisory scan and SPDX SBOM.** Every GitHub Action in
  `.github/workflows/` is pinned to a 40-hex commit SHA (checkout v5 `fbc6f399`, rust-toolchain
  stable/nightly/1.89 `e3de266d`/`433b3478`/`e7034d06`, rust-cache v2 `d1527c8f`, upload-artifact v4
  `ea165f8d`), with explicit `toolchain:` inputs so a SHA pin still selects the intended release.
  Every workflow now grants only `contents: read`, and all Dockerfile base images carry manifest
  digests (`rust:1.93-bookworm`, `debian:bookworm-slim`, `node:22-alpine`, and
  `nginx-unprivileged:1.27-alpine`; the terminal base moved to `ghcr.io` for digest-retrievable
  pulls). `scripts/check-pins.py` enforces the SHA/digest/permissions rules and runs in the main CI
  `check` job. New `.github/workflows/security.yml` runs `cargo audit` over all eight lockfiles
  (including `match_engine/fuzz`) nightly/on lockfile changes and publishes one SPDX 2.3 SBOM per
  lockfile with `cargo sbom` as a 90-day artifact. Cargo-graph cleanup removed both open RustSec
  vulnerabilities without an ignore: `actix-web` now disables its default `http2` and `cookies`
  features (`h2 0.3`/`cookie 0.16` leave the lockfiles; gRPC keeps `h2 0.4`), and `kube` is built
  rustls-only so its `openssl-tls` backend is not enabled. RUSTSEC-2026-0600 remains as a
  documented ignore in `k8s_control_plane/.cargo/audit.toml` for kube 5.0 (the 5.2+ fix needs Rust 1.95, above the 1.89 MSRV); the
  advisory job asserts every other lockfile is clean. Checks: all eight lockfile audits exit 0,
  `cargo check --locked`/clippy/test for engine, order system, control plane, spot/perp/options
  ledgers and market data, plus the Rust 1.89 MSRV check. The pin gate reports 5 workflows and 11
  Dockerfiles clean.

- **2026-12-13 — terminal socket singleton: one private desk stream plus one public feed.**
  After spot→perp→options the page could show separate assets and event sockets for several
  products. The desk now uses one BFF `/demo/api/private/stream?target=…&user_id=…` socket that
  multiplexes `{type:"assets"}`, `{type:"events"}` and `{type:"resync"}` frames (one task for the
  one-second balance read, one for the engine long-poll). `usePrivateFeed` replaces the separate
  assets/events hooks, so a target switch closes the old socket and opens exactly one new desk
  socket. The wallet reuses the desk socket when its perp target matches the active market. On the
  options view the desk socket is closed and the Binance-style `/private/stream` listen-key socket
  is the only private connection; leaving options closes it and reopens the desk socket. Live
  instrumented switch spot→perp→options→wallet→spot: at each stable view exactly **1** private
  socket (perp desk stream → options listen-key stream → wallet perp assets → spot desk stream),
  with no perp or gbpusd assets/events sockets left behind, plus one public `/md/ws`. The options
  stream remains a distinct protocol, but the private sockets are mutually exclusive. The desk and
  public base feeds are also suspended on wallet/options views, so a hidden view does not keep
  streaming.
  A cross-browser-tab `LiveTabProvider` is now a **lease**, not a one-shot broadcast: a tab writes
  `{id, at}` to localStorage, reads it back, and stays live only when it sees its own claim; a 2 s
  heartbeat refreshes the lease and notices a newer claim, and a claim older than 6 s can be taken
  over (a crashed tab cannot strand the terminal). BroadcastChannel and storage events are wake-ups
  for that same check, so a missed message cannot leave two tabs live. Claims are ordered by
  timestamp then tab id. Background tabs release and disconnect both the private and public feeds;
  the options page is inert while not live. Three open Spots/Perpetuals/Options tabs resolve to one
  `data-live-tab=true` tab and one active desk/options private socket.
  The per-switch growth had four causes, all fixed: `MarketFeed`'s close handler unconditionally
  nulled `this.ws` and scheduled a reconnect even when the closing socket had already been replaced
  (stale close → duplicate `/md/ws` per switch); `useOptionsMarket` could open a second global
  `/md/ws` as a fallback instead of using REST until discovery caught up; `useOptionsPrivateStream`
  could open a socket from a stale listen-key fetch after its effect was cleaned up; and
  `close()` on a socket still in CONNECTING can leave Chrome in CLOSING and hold the server
  connection until timeout. `src/lib/socket.ts` now defers that close until `open`, the public feed
  debounces its live-tab disconnect by 250 ms so a handover does not churn the socket, and every
  private hook (desk, wallet assets, options listen key) uses the same close path. The same module
  enforces a page-wide **single private socket**: registering the desk/wallet/options socket closes
  the previous one, a superseded socket does not reconnect, `pagehide`/`hidden` closes it, and
  `data-private-sockets` exposes `1`/`0` for diagnostics. An 11-switch Spots → Perpetuals → Options
  → Wallet soak kept `data-private-sockets="1"` throughout, a 12-switch soak left the live tab with
  exactly one `/md/ws` plus one private socket and non-live tabs with **zero**, and a direct BFF
  probe (open 10 desk sockets and 3 options listen-key sockets, close them) dropped back to one
  established connection, so the server does not leak either. `Chart`/`OptionsChart` now guard every
  post-dispose series/time-scale call (and wrap `remove()`), fixing the `Object is disposed`
  console error during view switches. Checks: order_system 110 tests + fmt/clippy, terminal
  tsc/build and 20 tests. Images: BFF `singlews57v`, terminal `livetab57w13`.
- **2026-12-13 — product-switch WebSocket audit: suspend the inactive product's streams.**
  Instrumented `WebSocket.prototype.send/close` while switching Spots → Perpetuals → Options →
  Perpetuals. Private product sockets closed correctly (spot/perp `/demo/api/private/assets` and
  `/events`; options `/private/stream`), and spot↔perp swapped `/md/ws` subscriptions with matching
  `UNSUBSCRIBE`/`SUBSCRIBE`. The leak was options view: the app-wide `/md/ws` kept the last
  spot/perp symbol's `bookTicker`/`depth`/`trade`/`markPrice`/`kline` streams subscribed alongside
  the option streams. Added `baseActive`/`setBaseActive` to `MarketFeedProvider`; App sets it false
  for the options view, so `syncWanted` removes the spot/perp streams while the same `/md/ws`
  socket carries `optionMarkPrice`, option OI and the contract book/tape. Base book/tape/bars are
  reset and the TDengine history seed is skipped while suspended. Live logs now show
  `UNSUBSCRIBE btcusdt-perp@…` when entering options, option `UNSUBSCRIBE` plus `/private/stream`
  close when leaving, and one `/md/ws` (no `/mdopt`). Also scoped option OI subscriptions to the
  displayed expiry (12-14→12-25 swaps one stream instead of keeping all four) and made a contract
  switch use the target contract id, so it is a clean old-contract `UNSUBSCRIBE`/new-contract
  `SUBSCRIBE` rather than briefly re-subscribing the old contract while its spec request finishes.
  Checks: terminal tsc/build and 16 tests. Image: terminal `wsaudit57u3` (BFF unchanged
  `privsnap57s2`).
- **2026-12-13 — options chart Contract/Underlying tabs use the shared tab style.** The
  `options-view-tabs` buttons had no CSS rule, so the browser rendered raw default buttons
  (`Arial 13.3px`, gray outset border). Grouped `.options-view-tabs` with the existing
  `.options-workspace-tabs` rules: mono 600 10.5px, muted inactive color, accent text/border/tint
  for the active tab, matching the Chain/Chart & book switch. Live computed style: active
  `Contract` is `rgb(240,185,11)` with the accent tint; `Underlying` is `rgb(132,142,156)`.
  Image: terminal `styletabs57t` (BFF unchanged `privsnap57s2`). Checks: terminal build.
- **2026-12-13 — options overview moves to the private SNAPSHOT push.** The terminal still read
  `/options/v1/overview` on private-stream bursts (coalesced to 2 s), which was a 210 KB ledger-wide
  pull per refresh. The BFF now pushes the full `UserOverviewView` as a `SNAPSHOT` frame on connect
  and after user events, coalesced to at most one per user per 2 s by a snapshot task; events only
  mark the user dirty, so a trailing event is still delivered after the interval. The terminal
  applies `SNAPSHOT` directly as its account/position/order source; REST is only the first-paint or
  disconnected fallback (5 s fallback, 30 s reconciliation while disconnected). Live on the exact
  deep link over 12 s: **0** `/options/v1/overview` HTTP calls and **1** `/private/stream` socket;
  a direct socket received `SNAPSHOT` + order/account updates for a placed/cancelled order (539
  frames during the active lab burst). Checks: order_system 110 tests + fmt/clippy, terminal
  tsc/build and 16 tests. Images: BFF `privsnap57s2`, terminal `privsnap57s`.
- **2026-12-13 — options overview is addressed by the selected contract.** The page always called
  `/options/v1/overview?symbol=QQQ-261225-600-C`, the first pricer target in the family, because
  `useOptionsPortfolio` was wired to `source` rather than `selectedTarget`. The overview is
  ledger-wide: `symbol` selects the ledger/cell, and 600C, 640C and 261214-640-C all returned the
  identical 210,868-byte snapshot. The portfolio now uses `selectedTarget` (deep-link contract first,
  then the chain selection), so the deep link above calls
  `symbol=QQQ-261214-640-C`; the mark/chain seed still uses the first pricer source because those
  are cell-scoped. A selection change within the same underlying keeps the visible snapshot while
  the refetch runs, and private-stream bursts are coalesced to at most one overview read per 2 s
  (plus the 30 s reconciliation). Live deep-link check over 12 s: every overview call used
  `QQQ-261214-640-C`, the chain seed remained `QQQ-261225-600-C` (underlying-wide cell selector),
  and the ticket still showed `QQQ-261214-640-C`. Checks: terminal tsc/build and 16 tests. Image:
  terminal `overviewsym57r2` (BFF unchanged `eventspush57q2`).
- **2026-12-13 — match events move from a 700 ms REST cursor poll to a private push socket.** The
  terminal re-issued `/demo/api/events?after_log_index=…&after_ordinal=0&limit=500` every 700 ms
  while the target was idle, repeating the same page. The BFF now serves
  `/demo/api/private/events?target=…&limit=500`: a fresh connection starts at the retained **tail**
  and sends a `resync` frame instead of replaying the whole window, live pages are sent only when
  events exist, and a reconnect cursor outside retention resyncs to the tail. The terminal's
  `usePrivateEvents` hook replaces the poll loop, keeps the last cursor across reconnects, pauses
  with the desk, and clears/sorts/dedupes pages with the same 5,000-event soft cap. `GET
  /demo/api/events` now accepts `wait_ms` (≤1000) and remains the snapshot/fallback read. Live
  evidence: the perp page over 12 s made **0** `/demo/api/events` HTTP calls and opened **1**
  private events socket; a direct socket test received the tail `resync` and then `rested` +
  `cancelled` events for a placed/cancelled order (sequence 51282); the terminal tab showed
  `Fills & events 2` after the same order/cancel. Checks: order_system 110 tests + fmt/clippy,
  terminal tsc/build and 16 tests. Images: BFF `eventspush57q2`, terminal `eventspush57q2`.
- **2026-12-13 — perp assets move from REST polling to a private push socket.** The perp desk polled
  `/demo/api/assets?target=btcusdt-perp&user_id=1` once per second and the Wallet page polled it
  every three seconds. The BFF now serves a same-origin
  `/demo/api/private/assets?target=…&user_id=…` WebSocket: it sends the `AssetsState` snapshot on
  connect and then only when the balance changes (one server-side read per second; the perp target
  reuses the existing one-second `GetUserState` cache). The terminal uses a new `usePrivateAssets`
  hook with reconnect/backoff, visibility pause/resume and a REST fallback after a 2 s handshake
  grace; `useDesk` and `useWallet` stop polling perp assets while the socket is healthy. Live on
  the perp page over 10 s: **0** `/demo/api/assets` requests and **1** private socket; on the
  Wallet page the perp `/assets` request is **0** while the pushed collateral still displays
  (`93,853.846758 USDT` free). A direct socket test received the initial snapshot and subsequent
  balance deltas. Spot/options wallet cards still poll `/demo/api/assets` (next slice if wanted).
  Checks: order_system 110 tests + fmt/clippy, terminal tsc/build and 16 tests. Images: BFF
  `assetspush57p`, terminal `assetspush57p4`.
- **2026-12-13 — spot ticket rejects off-step price/quantity before the ledger hold.** A GBP/USD
  order for `0.00001 GBP` returned the durable `202`, reserved funds, reached the spot dispatcher,
  and the engine rejected it as `invalid_order`; the reported intent `213283003389065406877271659117956137909`
  is that order (price `1.3091`, engine sequence `72286`, `log_index 19728`). The GBP/USD
  `base_lot` is `0.01`, so the volume was below one step. The BFF now validates the engine symbol
  `price_tick`/`base_lot` for base-volume spot placements, batches and amends before the ledger
  hold, returning `400` with the step. The ticket applies the same check (exact BigInt decimals;
  quote-volume spot orders skip the base-lot check) and the spot dispatcher now logs the engine
  `RejectReason` for any future engine rejection. Live checks: the invalid body returns
  `400 spot volume 0.00001 is below the 0.01 minimum quantity step`; the ticket shows
  `Invalid ticket · Amount must be a multiple of the 0.01 GBP step` with zero `/demo/api/orders`
  requests; a valid `0.01 GBP` buy at `1.30000` went `202 → open` at sequence 78508 and cancelled
  cleanly; an amend to `0.001` returned the same `400` and left the original order open (sequence
  78712, then cancelled). Checks: order_system 110 tests + fmt/clippy, ledger 75 lib tests +
  fmt/clippy, terminal tsc/build and 16 tests. Images: BFF `spotstep57o`, terminal `spotstep57o`.
- **2026-12-13 — perp ticket rejects off-step price/quantity before reserving margin.** A
  `BTC/USDT` perp order for `0.00001 BTC` returned a durable `202` from the BFF, reserved its
  margin, reached the dispatcher, and the engine rejected it as `invalid_order`; the reported
  `7718697888078150770331` is that order (`log_index 7896`, engine sequence 33489). The instrument
  `qty_step` is `0.0001 BTC`, so the volume was below one step. The BFF now checks the instrument
  `price_tick`/`qty_step` before `PlacePerpIntent`, conditional placement and amend, returning
  `400` with the step before any hold or intent. The ticket applies the same check (exact BigInt
  decimal arithmetic) and shows the step without a request. The dispatcher also logs the engine's
  `RejectReason` for any future engine rejection. Live checks: the invalid body now returns
  `400 perp volume 0.00001 is below the 0.0001 minimum quantity step`; the ticket shows
  `Invalid ticket · Amount must be a multiple of the 0.0001 BTC step` with zero
  `/demo/api/orders` requests; a valid `0.0001 BTC` order went `202 → open` at sequence 41415 and
  cancelled cleanly (a second check on the rebuilt BFF opened 41417 and cancelled). Checks:
  order_system 106 tests + fmt/clippy, perp_ledger 132 lib + integration tests + fmt/clippy,
  terminal tsc/build and 16 tests. Images: BFF `perpstep57o2`, terminal `perpstep57o2`.
- **2026-12-13 — options page traffic: one overview snapshot + websocket pushes.** The page was
  polling `/options/v1/state` once for the selected target (1 s) and once per portfolio target (up
  to 64 targets every 2 s), plus `/options/v1/orders` (1.2 s), a 1 s chain read and the hidden
  spot/perp desk state/assets/events poll. Every state response is ledger-wide, so the portfolio
  fan-out was pure duplication. Added `/options/v1/overview` (the ledger's `user_overview` in one
  read: account, every position, orders, transfers, settlements, aggregate risk); the terminal
  fetches it on load, on a private `/private/stream` event (250 ms debounce) and every 30 s as
  reconciliation. `useOptionsAccount` now only resolves the contract; orders/transfers/settlements
  come from the overview. The static chain now comes from the BFF target catalog
  (`optionsExpiryTs`/`optionsStrike`/`optionsRight`), not a chain poll. One `/options/v1/chain`
  snapshot at page load seeds last/OI/volume; it is not repeated. The public
  `<underlying>@optionMarkPrice` stream then patches every chain row's mark/IV/Greeks/stress/BBO,
  last and volume at 500 ms, and `<underlying>@optionOpenInterest@<expiry>` supplies OI (one
  subscription per expiry). The market-data terminal profile was conflating `optionMarkPrice` as
  latest-value and delivered only the newest contract per window; the stream is now sequenced
  (`StreamKind::OptionMark`) and all 146 pricer contracts arrive. OI is sequenced too, so one
  expiry subscription covers every contract. The per-contract `/options/v1/mark` hook remains only
  as a startup/stream-unavailable fallback: it waits 5 s for the socket map to populate and then
  makes no calls when the stream is healthy. The spot/perp desk poll is paused on the options view
  and `/md/ready` moved from 2 s to 10 s.
  Live on the reported `QQQ-261214-640-C` page over 10 s: `/options/v1/state` **0**,
  `/options/v1/orders` **0**, `/options/v1/mark` **0**, overview **2**, chain **1** (one-shot
  seed, not polled), desk state/assets/events **0**, zero `/mdopt`, one `/md/ws`; chip `mark
  live`, ticket not stale (last **4.33** from the seed, mark 4.325 from the socket), 22 chain rows,
  order history and transactions from the overview. The `qqq@optionMarkPrice` subscription
  delivered **146 distinct contracts** (584 frames in 4 s). A live place/cancel through the private
  stream moved open orders 0→1→0 and order history 6→7 while overview moved 2→5→6 and
  `/options/v1/state` stayed 0. Checks: `order_system` 102 tests, fmt/clippy; terminal
  check/build/6 tests; market-data fmt/clippy and 135 lib + WS tests. Images: BFF
  `chainfields57n`, terminal `chainstream57n5`, market data `chainfields57n`.
- **2026-12-13 — one market-data WebSocket for the options page.** The options page opened
  `/md/ws` (the app-wide `MarketFeedProvider`) plus `/mdopt/ws`: `useOptionsMarket` built its own
  `MarketFeed` for the contract book/tape and `useOptionUnderlyingMark` built another for
  `<underlying>@optionMarkPrice`. The global `/md/info` already carried every options feed, so the
  two were pure duplication. `MarketFeedProvider` now exposes `subscribeFeed` (extra symbol on the
  shared socket, dispatched by frame `s`) and `subscribeStream` (fully-qualified streams whose
  frames are keyed differently); both are reference-counted into the provider's single wanted set.
  `useOptionsMarket` resolves the contract feed from `/md/info` by engine `symbolId` and rides the
  shared socket; `useOptionUnderlyingMark` subscribes to `<underlying>@optionMarkPrice` on the same
  socket and filters the per-contract frames by `u` (the publisher keys `s` by contract, not by the
  subscribed underlying). `/mdopt` remains only the fallback when the global feed does not cover
  options. `/md/info` is now refreshed every 30 s and compared on its routing fields, so dynamic
  discovery or a feed restart reaches the shared subscriptions without a page reload. Live terminal
  `onesock57i4`: a fresh options tab made **one** WebSocket request (`ws://…/md/ws`), **zero**
  `/mdopt/ws` and **zero** `/mdopt/info`; mark chip `mark live`, underlying moving, chain 22, BFF
  mark poll stayed at 6 across 8 s. The service's connection gauge can retain a socket from a
  closed tab until its session drains; the per-tab network list is the authoritative count.
- **2026-12-13 — options targets are addressed by contract symbol, not the internal id.** The
  per-contract target id (`qqq-600c`) is a control-plane/engine `TradingSymbol` name, but the
  terminal was sending it as `?target=…` to every native `/options/v1` read and it appeared in
  response `target` fields, transfer legs, the assets response and the order status URL. Fixed by
  deriving the public id (`QQQ-261225-600-C`) from the catalog terms in the BFF target file:
  `BackendInfo.id`/`label` and every response/status URL/transfer/assets path now use the symbol;
  `DemoApp::options_backend`/`options_backend_by_symbol` resolve both the symbol and the internal
  id, and the native routes accept `symbol=` first (`target=` stays for operator scripts and older
  target files). The terminal client sends `symbol=` for chain/contract/mark/state/orders/margin,
  places with `symbol`, and resolves the options market-data feed from `/info` by the contract's
  engine `symbolId` so `market_data_symbol` is omitted from the options target payload. The
  `BackendInfo` label is the canonical symbol, and the chart note shows the contract symbol rather
  than the feed topic.
  Live `symbol57h3`: `/demo/api/backends` options id/label `QQQ-261225-600-C` with **0** lowercase
  `qqq-` strings; `/options/v1/state?symbol=…` 200 (`target`/`symbol` = canonical), old
  `?target=qqq-600c` still 200; a live 1-lot place returned `202` with
  `status_url=/options/v1/orders/…?symbol=QQQ-261225-600-C`, bound/open at sequence 6, and the
  symbol cancel reached `Cancelled` with the hold released. Browser: 221 options XHRs, **0**
  `target=` and **0** internal ids; mark poll stayed at 6 across 8 s, chip `mark live`, chain 22,
  WS source active, no errors. Checks: `order_system` 102 tests, fmt/clippy; terminal check/build/6
  tests. Images: BFF + terminal `symbol57h3`.
- **2026-12-13 — options mark travel path: push instead of a 1.5 s BFF poll.** Trace: `options-pricer`
  publishes a `MarkView` every 1 s (`--refresh-ms 1000`) on NATS `<prefix>.mark.<underlying>` and
  HTTP `/v1/mark/{underlying}`; `market_data_system` `options_mark` maps each contract to its
  discovered feed symbol, merges the live BBO and publishes `<underlying>@optionMarkPrice` and
  `!index@arr` on the WS. The terminal header/chart instead polled the BFF
  `/options/v1/mark?target=…` every 1.5 s; each call read the contract spec (ledger, 1 s cache), the
  pricer HTTP and the replicated ledger mark. Fixed by `useOptionUnderlyingMark`, which subscribes
  to the published `<underlying>@optionMarkPrice` stream (sampled at 500 ms) and makes the BFF poll
  fallback-only while the stream is unavailable. `mark_json` now reads the ledger mark only when the
  pricer has no entry, and `PricerClient` caches the pricer mark for 750 ms. Market-data `/info`
  advertises `optionMarkPrice`/`optionTicker`/`optionOpenInterest` (market-data `markpath` image
  built for the next feed roll; the terminal subscription already works on the current build).
  Live: terminal `markstream2` + BFF `markcache`; after a reload the `/options/v1/mark` resource
  count stayed at **6** across an 8 s window (previously +5), the chip showed **mark live**,
  underlying **640.39**, the chain rendered 22 rows and the BFF mark endpoint returned the pricer
  mark/limits.
- **2026-12-13 — #57g O(1) LiveContract target lookup.** `render_option_ledger_service_with_live`
  and the BFF `optionsDiscovery` renderer build one `HashMap<(contract, target), &LiveContract>`
  (`live_option_targets`) and use O(1) lookups; the previous per-binding
  `live_contracts.values().find(...)` scan is gone. The rendered `targets.json` and
  `options-targets.json` are unchanged (the quickstart phase/chain-revision assertions pass), so
  this is a pure control-plane CPU win on the 146-contract/148-LiveContract reconcile. Live
  control plane `target57g2` (operator + manager): both target ConfigMaps stayed **byte-identical**
  (`quick-options-ledger-targets` `41b54a1f…`, `quick-orders-options-targets` `eff84c90…`,
  revision 425, 146 targets each), the options chain stayed **146/146** and the operator logged no
  warnings/errors.
- **2026-12-13 — #57f copy-on-write snapshots and indexed history pages.** `Inner.state` is now
  `Arc<OptionState>`: a snapshot takes an O(1) Arc under the lock and encodes the immutable view in
  `spawn_blocking`; a write that overlaps the encode pays one state copy (recorded as
  `options_apply_cow_clones`). The status `/metrics` exposes
  `options_snapshot_{count,last_duration_ms,last_clone_us,last_encode_ms,last_write_ms,last_bytes}`
  and `options_apply_cow_{clones,last_us}`. The history/console reads now use derived indexes:
  newest-first per-user liquidations, a global newest-first order index, a global oldest-first
  pending-outbox index, a per-user settlement set, and a `BTreeMap` account page. Measured at 100k
  positions: **2 µs** Arc clone, 130 ms encode, 38 ms write, 6.28 MB, 170 ms total; the worst-case
  overlapping-write copy is **8.1 ms**. A 1M-position rerun uses the same measurement with more
  memory; the checked-in test uses 100k to keep `cargo test` fast. Tests cover the index ordering/
  bounds, the large snapshot metrics, and the status metric names. Live `snap57f`: `/metrics`
  exposed the new lines, a temporary 5 s snapshot interval built 8 snapshots on the live ledger
  (last 21 ms total: 2 µs clone, 10 ms encode, 10 ms write, 3.03 MB) and the next restart loaded
  the v3 snapshot with stats/positions intact; the worker supervisor stayed **5/5** and the options
  chain **146/146**. The interval was restored to 1800000 ms after the check.
- **2026-12-13 — #53b spot/perp `MarketDataRegistration` and discovery-first feeds.**
  `k8s_control_plane/src/feed.rs` is now the single derivation for the engine publisher args, the
  `LiveContract.feed` block and the `MarketDataRegistration` CR: a declared feed group wins over a
  shard-pinned prefix, then a discovery-only service gets a unique `md.<cell>.<service>.<symbol>`
  subject prefix. A feed group's stream base is an eight-id stride per symbol so two symbols in
  one group cannot overlap. `render_shard` writes one registration per active spot/perp deployment
  (product-classified; options stay with the options-ledger renderer), applied before the engine
  StatefulSet; `MarketDataService.spec.discovery.k8s` services render no static
  `--symbol`/`--nats-subject-prefix`/`--nats-stream-base` args, so a new spot/perp contract needs no
  market-data rollout. The operator's feed status now uses the live `/ready` symbol map for
  discovery services, and a configured mark source waits for its discovered symbol runtime instead
  of being dropped at startup. Tests cover the registration/engine feed match, the discovery-only
  Deployment args, the per-symbol stream-base stride, the discovery fallback prefix and the
  product-scoped registration names. Live: control plane `final53b`, market data `final53b`,
  options ledger `batched57e`; **148 registrations** (146 options + `spot-gbpusd` +
  `perp-btcusdt-perp`), market-data `Ready` with "148 symbols ready", no static `--symbol` args,
  spot/perp `bookTicker` and perp `markPrice` WebSocket frames, both `LiveContract`s `trading`
  with `feedReady=true`, and the options chain **146/146 ready** (the discovery-state gate also
  fixed the idle-chain `ready: 0`). Market-data startup still re-adds the full set sequentially
  (~10 min on the loaded lab TDengine); the old pod served until the new set converged on this
  roll, but a startup-complete readiness gate is a follow-up.
- **2026-12-13 — #57e batched options workers and bounded rollouts.** `options-risk` and
  `options-expiry` now accept a repeated `--contract` list and drive every contract in one process;
  `options-expiry` reads per-contract terms from the rendered `expiry-N.json`
  (`--contracts-file`), and its child name carries the file fingerprint so a listing rotation
  replaces that child instead of leaving stale terms. The supervisor renders one batched expiry and
  one batched risk child per cell (5 children for the 146-contract quickstart instead of 295),
  starts/stops at most `workers.rolloutBatch` (default 8) changed children per reconcile tick, and
  `spec.workers.contractsPerWorker` (default `0` = per cell) optionally shards a huge chain.
  `supervisor` is now the default `OptionLedgerWorkers.mode`; the per-contract Deployment mode
  remains for isolation/diagnostics. The 1,024-child cap is a pathological-config safety net
  rather than the ~500-contract operating limit. Tests cover multi-contract risk/expiry sets,
  unknown-contract isolation, per-contract expiry terms, chunking and the bounded start batch.
  Live (`batched57e`): the supervisor converged to **5/5 children** (`dispatcher`, `ingestor`,
  `bridge`, `expiry-0-96ecb19d`, `risk-0`); the risk child carried all 146 `--contract` ids and
  the expiry child read 146 entries from `expiry-0.json`; supervisor CPU fell from ~155m to ~26m
  in the same 60 s window; `options-risk --once --contract 11 --contract 12` scanned two contracts
  against the live ledger, and the options chain reached 146/146 ready.
- **2026-12-12/13 — options ledger #57a–#57d and #50c.** **#57a** added the derived
  `(contract,user)` position index and `positions_by_contract`; the risk worker pages only its
  contract (supervisor idle ~31–35 mCPU after the change). **#57b** added the incremental
  per-contract OI/position counter; `contract_risk(s)` no longer scans positions. **#57c** added
  follower-preferred postcard reads (`ReadRequest.binary`) with the `min_seq` barrier, leader
  fallback and a JSON mixed-version fallback; a three-voter HA test covers a follower member read.
  **#57d** added `optionsExpiryTs`/`optionsStrike`/`optionsRight` to the dynamic target file so
  the BFF resolves an option symbol from the catalog without probing every backend. **#50c** now
  charges the liquidation penalty from collateral left after cost/fee, credits the paid amount to
  the insurance pool and folds the unpaid remainder into the close deficit; wire/snapshot are
  **v3** (v2 snapshots migrate with `penalty: 0`). Live: options ledger/BFF `penalty50c`, pricer
  `penalty50c`, 295/295 children, 146/146 chain; OI, chain, ticker/depth and the existing v2
  liquidation record read back healthy with `penalty: 0`.
- **2026-12-12 — TODO queue consolidation.** Removed completed ranked rows **#53a**, **#54-S3**
  and **#49c** from the active queue; their evidence stays in the entries below. Added **#57a–#57g**
  from the options ledger performance/scale review and re-ranked the remaining work into one queue
  (**18 P1 and 9 P2**). Also corrected the stale two-worker-pod and static-target-file notes in #54.
- **2026-12-12 — spot `gbpusd` close-only incident.**
  Target 1 (`gbpusd`) was closed at 10:25:50 with reason `ledger rejected ingest: amend_pending`.
  The page was a fill racing a pending amend; the amend confirmed and the ingestor later applied
  the page (cursor 38), but the close-only gate stayed because only an operator can reopen it.
  `ledger-cli reconcile --target 1` was clean (1 engine order, 1 ledger intent, no mismatches), so
  the target was reopened at seq 4636; a post-only GBP/USD buy bound at engine sequence 46 and a
  cancel completed, and the book/ledger match again. Root fix: the ingestor now retries an
  `AmendPending` rejection for the same 5 s grace as an unknown sequence before closing the target
  (`ConfirmAmend` lands just after the engine write; a stuck amend still closes after the grace).
  Unit test `amend_pending_waits_for_confirm_grace_then_closes` covers it; the live ingestor rolled
  to `matchengine-ledger:amend-grace`, target status is open, `ledger_targets_close_only=0`, and a
  follow-up spot order dispatched and cancelled normally.
- **2026-12-12 — local terminal private-stream 403.**
  The terminal nginx forwarded `Host: $host`, which drops the port; behind the `127.0.0.1:8080`
  port-forward the BFF's same-origin check saw `Origin: http://127.0.0.1:8080` against host
  `127.0.0.1` and rejected `/private/stream` with 403. The BFF locations now send
  `Host: $http_host`; the handshake reaches the key check and the options page private stream
  connects with no console errors.
- **2026-12-12 — spot terminal `!index` 400s.**
  `/md/info` lists the synthetic option streams `!index` and `!optionSymbol` before tradeable
  symbols. The shared feed seeded from the first entry, the spot selector classified unknown
  symbols as spot, and `?view=spot` therefore polled `/demo/api/state|assets|events` and
  `/md/klines` with `target=!index`; the BFF and history service rejected each with 400. The feed
  now seeds from the first non-synthetic symbol, the spot/perp selectors only list symbols with a
  matching desk target, and the App switches to a valid target when the active view's symbol has
  none. Live terminal `spot-target`: a fresh `?view=spot` load has zero failed requests and the
  GBP/USD book/trades render.
- **2026-12-12 — options worker-supervisor idle CPU.**
  Root cause was not the supervisor process (about 1m): the combined 295-child pod ran one expiry
  child per contract at 250 ms and one risk child per contract at 1 s, all against one 1-core
  cgroup. The 146 risk children each read the contract, the contract risk row and a **global**
  `positions_page` on every tick (~438 ledger reads/s); the expiry children woke 4x/s even though
  the spec cache skipped the ledger read; the ingestor re-issued 146 engine event long-polls every
  250 ms. The pod averaged ~117m CPU and showed cgroup throttling during aligned bursts. Fix: idle
  defaults are now `pollMs: 1000` (event long-polls still return as soon as the event log advances,
  so fill delivery is unchanged) and `riskIntervalMs: 2000`; the risk child caches the immutable
  contract spec for 30 s; the supervisor now replaces a running child when its args/binary change
  instead of waiting for a pod restart. Live: 146 contracts / 295 children dropped from ~117m to
  ~47m CPU (60 s cgroup average; top samples 46-63m) with 295/295 children ready and the ledger
  chain 146/146. The risk child also caches the contract spec for 30 s (risk CPU ~27m → ~21m). A
  live `riskIntervalMs` 2000 → 2500 → 2000 edit replaced only the 146 risk children with the
  supervisor pod UID unchanged (15 s and 75 s ConfigMap propagation), proving the changed-spec
  restart. Follow-up: a contract-scoped `positions_by_contract` read/index so a risk child
  does not page the global position table (latent cost at 1M positions), and an optional batched
  risk process.
- **2026-12-12 — #54-S3 LiveContract-driven dynamic target catalog.**
  The operator now renders the reloadable options target files from the `LiveContract`
  projection: `<cell>-targets` (`targets.json`) and `<system>-options-targets`
  (`options-targets.json`) carry a root `catalogRevision` plus per-target `phase`, `chainRevision`
  and `liveRevision`. `LiveContract.status.chain_revision` is sourced from
  `OptionLedgerService.status.chain.revision`, and `status.family_shard`
  (name/phase/ready/replicas/children) exposes the supervisor shard. `LiveContractEngine` and each
  engine member carry the numeric `raft_id`. The BFF, `options-dispatcher` and `options-ingestor`
  parse the revision and log it on reload while still swapping the target set only on a content
  hash, so a new strike or expiry hot-adds without a rollout and an unchanged revision costs no
  reload. Tests cover the projection fields, the annotated cell/system target files and the
  revision parsing in both workers. Live: 146/146 targets annotated at `catalogRevision` 364,
  `LiveContract.status.chain_revision` 364, family shards `quick-options-qqq-261225` +
  `quick-options-261214/15/16`; the BFF, dispatcher and ingestor each logged one revision-364
  reload and no idle reload; a post-only 600C buy bound and cancelled with the hold released.
- **2026-12-12 — #53a `LiveContract` read-model projection.**
  Added the namespaced `LiveContract` CRD (`livecontracts.matching.io`, status subresource) and an
  operator-only projector that joins the catalog and engine/market-data/ledger observations into
  one document per contract. Spot, perpetual and options contracts are named
  `<product>-<contract_id>`; `spec` holds terms, engine placement/member set, feed identity, the
  options ledger reference, grouping and the audit source list; `status` holds the phase,
  readiness, leader, contract-applied flag and a monotonic per-contract `revision`. The projector
  writes only changed documents; unchanged reconciles leave `status.revision` and timestamps alone.
  Options phase follows the replicated ledger status when present and the listing calendar
  otherwise. B1 left `risk`, `settlement`, `chain_revision` and spot/perp ledger status for
  #53d; the #53b feed slice, #53c group projection and #53d settlement/tombstone slice are
  landed. The operator loads existing objects during `load_view`, and the manager's CRD
  catalog store ignores the derived kind.
  Live quickstart evidence: the CRD/RBAC were applied, then the `live-contract3` operator image
  created **148 objects** (146 option + spot GBP/USD + perp BTC/USDT) with
  `live_contracts=148` on the first reconcile and `live_contracts=0` on idle reconciles; the
  static 261225 call is `phase=trading`, a generated 261214 call is `phase=ready`, and
  spot/perp are `phase=trading`. `status.revision` stayed 1 with an unchanged `updatedAtMs` across
  idle reconciles. A follow-up projection fix for the static spot/perp feed prefix rewrote only
  those two objects (`live_contracts=2`, revision 2) while every option stayed at revision 1,
  demonstrating the per-contract diff path. The projected documents carry terms, the
  supervisor/dedicated engine and member set, feed registration/prefix/readiness, the options
  ledger ref, grouping and status.
  Tests: `k8s_control_plane` fmt/clippy/`cargo test --locked`, including the CRD round trip and a
  quickstart projection/revision test (23 contracts, stable no-op, one revision bump on a ledger
  phase change). Design:
  [`docs/CONTRACT_BILLBOARD.md`](./docs/CONTRACT_BILLBOARD.md) §7.1.1.
- **2026-12-12 — one options worker-supervisor pod per cell.**
  `options-risk`, `options-expiry`, `options-dispatcher`, `options-ingestor` and `options-bridge` now
  run as children of one `options-worker-supervisor` pod per options cell. The supervisor's
  `workers.json` entries carry an optional per-worker `binary`, so the renderer emits one
  `<name>-workers` ConfigMap and one `<name>-worker-supervisor` Deployment instead of two
  per-component supervisor pods plus three singleton Deployments. The child count is
  `2 × contracts + 3`; the cap is 1,024 and cells above it are rejected instead of truncated. The
  pod template and child cap do not change on daily rotation, shutdown signals all children in
  parallel under a 60 s grace period, and the combined `workers` role is admitted to the options
  ledger API while the spot ledger policy admits the options-bridge child to the escrow API. The
  quickstart sizes the pod at 200m/512Mi requests and 1 CPU/1Gi limits; the 82-contract reference
  uses 100m/256Mi and 1 CPU/2Gi. The pod allocation scheme is in
  [`docs/options/OPTIONS_SYSTEM_DESIGN.md`](./docs/options/OPTIONS_SYSTEM_DESIGN.md#worker-supervisors-and-pod-allocation).
  Live quickstart evidence: the five worker pods became one
  `quick-options-ledger-worker-supervisor` pod with **295/295 children and 0 rejected**, measuring
  **~150m CPU / ~390Mi memory** (request budget fell from 430m/1120Mi to 200m/512Mi); `status.chain`
  stayed **146/146** after the operator's worker selector learned the `workers` role, and a
  post-only buy bound at engine sequence 4 and cancelled through the combined dispatcher/ingestor
  with the hold released. The pricer index-feed memory limit was raised from 32Mi to 128Mi: its
  OOM crash-loop left the pricer Service endpoint-less and blocked the operator's chain-anchor
  lookup, which in turn skipped the options render. Tests: `options_ledger` fmt/clippy/test;
  `k8s_control_plane` fmt/clippy/`cargo test --locked`, including combined-supervisor ConfigMap,
  NetworkPolicy and quickstart assertions.
- **2026-12-12 — options shard naming with underlying/expiry and state-preserving rename (#56 follow-up).**
  Generated date shards are named `<prefix>-<underlying>-<YYMMDD>`
  (`quick-options-qqq-261225`), and `OptionListingPlacement.templateShard` lets the static chain keep
  that name while `placement.shard` stays the generated-shard prefix. Renaming the live static
  `quick-options` shard would normally recreate its StatefulSet/PVCs and discard 20 per-contract
  engine logs, so `SymbolShard.spec.workloadName` pins the previous Kubernetes workload name: the
  catalog name is `quick-options-qqq-261225`, but the StatefulSet `quick-options`, headless/slot
  Services, pod DNS, labels, `data-quick-options-N` PVCs and retention selectors are adopted in
  place. The renderer, operator observation/actuation/rollout/status, reconcile plans, console
  proxy, image inventory, backup PVC selector and migration plans resolve Raft/DNS names through
  the pinned workload; validation requires a DNS label ≤45 characters, unique across shards and not
  shadowing another catalog shard. Generated date shards never inherit the pin. Retirement now
  deletes each contract's generated `TradingSymbol` (previously left orphaned) and finds date
  shards by their `matching.io/options-chain`/`-date` labels, so a date shard is still removed when
  an earlier reconcile already pruned its deployments.
  Live quickstart evidence: `quick-options-261211` finished with **42 `Delisted` contracts and 42
  settlements** (`contracts_settled: 42`, `settlements: 42`, zero pending outbox), then its 42
  `TradingSymbol` CRs, empty shard and 3 pods were removed (the PVCs were re-marked for deletion
  after a 7-day window, now the lab operator default).
  The rename of `quick-options` → `quick-options-qqq-261225` (operator paused, CR swapped, 20
  `shardRef`s and `templateShard` updated) reconciled with `applied=384 pruned=0`: the StatefulSet
  UID, all three pod UIDs, PVC UIDs and restart counts stayed identical, the shard reports
  `Ready 20/20`, and a cancel intent on a pre-rename order (engine sequence 2) settled through the
  ledger outbox → dispatcher → engine → ingestor with the hold released. The generated
  `quick-options-261214/15/16` shards remained `3/3` Ready throughout. Operator/manager image:
  `matchengine-k8s-control-plane:operator-workload2` (the image picker maps pinned workloads back to
  catalog shard names). Tests: `k8s_control_plane` fmt, Clippy,
  `cargo test --locked` (342 lib + integration), including the pinned-workload render and
  validation cases and the quickstart manifest assertion. Design:
  [`docs/options/OPTIONS_DAILY_EXPIRY.md`](./docs/options/OPTIONS_DAILY_EXPIRY.md) §11.1.
- **2026-12-12 — expiry supervisor idle CPU (contract-spec cache and settled short-circuit).**
  The quickstart expiry supervisor ran 146 children at a 250 ms cadence, and each child read the
  full replicated `OptionContractSpec` on every tick (~584 ledger reads/s) even when its contract
  was days from the cutoff. The measured pod CPU was ~115m, with the options ledger at ~131m.
  `options-expiry` now caches the spec for 30 s with an `Arc`, invalidates it on every local status
  write, returns immediately for a `Settled` contract (so it no longer submits an empty
  `SettleExpiryBatch` every poll when delisting is disabled), and logs only phase
  changes/cancels/settles instead of every tick. After the
  `matchengine-options-ledger:options-expiry-cache` rollout, the expiry supervisor measured ~34m
  and the options ledger ~36m averaged over 60 s, with `Ready 146/146` and all children running;
  the risk supervisor is now the largest worker at ~74m and is the next CPU target. Tests:
  `options_ledger` fmt/clippy/full suite; the settled-worker case now asserts no extra settlement
  page while still adopting the replicated price.
- **2026-12-11 — options lifecycle/ticker/OI, private Greeks/risk and NATS-KV listen keys (#49c-3/49c-4/49c-5).**
  Public market-data now serves `!optionSymbol` (time-derived registration phase, full refresh
  every 30 s), a 24 h rolling `<symbol>@optionTicker` emitted on BBO/trade updates, and
  `<underlying>@optionOpenInterest@<exp>` from a once-per-minute BFF `/eapi/v1/openInterest` poll
  on a separate task. The BFF reads the ledger's new bulk `contracts`/`contract_risks` keys and one
  pricer mark per underlying, so a chain-wide OI read no longer makes 146 per-contract reads. The
  private hub emits aggregate `GREEK_UPDATE` for held contracts and transition-only
  `RISK_LEVEL_CHANGE` from the new `UserOverviewView.risk`; the terminal keeps its REST mark poll.
  Listen keys moved to a shared NATS JetStream KV bucket (`quickstart-options-listenkeys`,
  60-minute max age) with a process-local fallback, `<bucket>.revoked` cross-replica close and an
  8,192-connection per-replica admission cap. The quickstart NATS config enables JetStream and the
  control plane renders the bucket/URL, the OI URL and the pricer/BFF NetworkPolicy egress.
  Lab evidence: `!optionSymbol` returned a `LISTED` contract; `qqq-261211-635-c@optionTicker`
  reported `o/h/l/c=1`, `v=2`, `n=2`; a `GREEK_UPDATE` carried delta/gamma/theta/vega and a
  `RISK_LEVEL_CHANGE` carried `health=1000`, `level=NORMAL`; OI returned
  `QQQ-261211-580-C`/`261211`; a key created on one BFF replica opened a socket on another; the
  `optionsMark`/`!index@arr` mark frames, private order pushes and `Ready 146/146` chain stayed
  live. 49c-5 evidence: a graceful ledger restart sent `1012` and the client reconnected; a BFF
  replica restart kept the NATS-KV key; a 5,000-connection burst returned 5,000 snapshots with zero
  errors in 9.9 s; cross-replica `DELETE` closed the socket on the other replica. A 10k capacity
  run and terminal mark adoption are optional follow-ups.
- **2026-12-11 — options mark/index public streams (#49c-3 mark/index).** The pricer `MarkView`
  entries now carry the canonical public contract `symbol` (rendered from the options control
  plane's `contracts.json`), and `MarketDataService.spec.optionsMark`
  (`underlying`/`underlyingId`/`pricerUrl`/`natsSubject`/`pollMs`) starts a market-data options
  mark source. The source subscribes to the pricer NATS subject (HTTP `/v1/mark/<id>` fallback),
  maps each mark to its discovered runtime symbol, merges the live BBO and publishes
  `<underlying>@optionMarkPrice` as one latest-value frame per contract (mark, IV, bid/ask IV,
  Greeks, stress IM/MM, `bo/ao/bq/aq`, `h`, epoch) plus `!index@arr` as the Binance index array.
  A quiet source republishes the last view with `h:false`. Synthetic stream owners (`qqq`,
  `!index`) are excluded from `/ready` so they cannot block the cell. The quickstart renders
  `optionsMark` for QQQ and the control-plane network policy admits the pricer port. Lab evidence
  on OrbStack: the pricer served 146 marks with `symbol`, and a `/market/stream` subscription to
  `qqq@optionMarkPrice`/`!index@arr` returned the contract mark frame and the index array. Tests:
  pricer symbol propagation, options mark decode/stale/payload, option stream parsing, the
  combined alias, and the control-plane render/validation. The lifecycle/ticker/OI,
  Greeks/risk and NATS-KV listen-key follow-up is the entry above.
- **2026-12-11 — options public aliases and private user-data WebSocket (#49c-1/#49c-2).**
  Market-data added `/market/stream` and `/public/stream` as bare control sockets or `?streams=`
  combined streams. `optionTrade`, `optionBookTicker` and `optionDepth…` normalize onto the
  engine feed names (`trade`/`bookTicker`/`depth…`); the combined wrapper keeps the client's
  subscribed spelling while the registry uses one canonical key. The options ledger added the
  additive server-streaming `StreamUserEvents` RPC (ordered per-user `OrderChanged`/`Fill`/
  `RiskChanged`/`TransferChanged` events derived from the existing apply loop, with a local
  bounded broadcast and a `resync` marker after lag) and `GetUserOverview` (one atomic all-contract
  account/positions/orders/transfers/settlements read). The BFF added `options_private.rs`
  (`OptionsWsHub`, a 60-minute process-local `ListenKeyStore`, one ledger feed per replica, and
  the Binance `SNAPSHOT`/`ORDER_TRADE_UPDATE`/`ACCOUNT_UPDATE`/`BALANCE_POSITION_UPDATE`
  projector), `/private/stream`, a native `/ws/<listenKey>` alias, and
  `POST/PUT/DELETE /options/v1/private/listen-key`; `/eapi/v1/listenKey` shares the same store.
  The terminal added `useOptionsPrivateStream`: it creates/keepalives a key, opens the same-origin
  socket, refreshes the account/orders/portfolio hooks on pushes, shows `private live` vs
  `polling`, and keeps the 1 s REST polls as the reconnect fallback. nginx proxies
  `/private/stream` with the WebSocket upgrade. Lab evidence (OrbStack quickstart, 146 options
  contracts): a native `SNAPSHOT` arrived immediately, a 1-lot QQQ buy pushed
  `ORDER_TRADE_UPDATE x=NEW`, amend pushed `x=AMENDMENT` with the new price, and cancel pushed
  `x=CANCELED` on the same socket with no poll in between; a combined
  `/market/stream?streams=…@optionBookTicker` subscription returned the wrapper with the alias
  name. Tests: ledger user-event/overview e2e, listen-key lifecycle/hub fan-out, combined alias
  and option-name normalization, and the existing 101 order-system tests. The follow-up lifecycle/
  ticker/OI, Greeks/risk and NATS-KV work is the entry above. No new pod, CRD or controller was
  added.
- **2026-12-11 — live-index 21-strike ladders and one supervisor per expiry chain.** The listing
  policy now runs `strike.anchor: live_index`, wants at least 20 strikes (`minStrikes`, default 20;
  `eachSide` default 10) and freezes a date's ladder once it has a consistent binding, so a moving
  index cannot shift contract ids across strikes. `placement.shardPerExpiry` clones the placement
  supervisor template to `<shard>-<YYMMDD>`; each clone gets its own NATS subject suffix and stream
  range, and the operator creates the generated `SymbolShard` before its deployments (RBAC now
  allows shard create/delete). The live-index resolver also accepts an `OrderSystem.spec.
  optionsDiscovery` pricer entry, so a discovery-only BFF no longer needs a static options target.
  The OrbStack quickstart materialized 12-11/12-14/12-15 as 21-strike ladders (580–680 at 5-point
  spacing, centered on the live QQQ index 627.92) in three new 3-pod supervisor shards:
  `quick-options-261211`, `quick-options-261214`, `quick-options-261215`, each running 42 children
  per pod. Together with the 20 static 12-25 contracts the BFF/terminal served 146 contracts/4
  expiries, `status.chain` reached 146/146 ready and `ChainReady=True`, and a 12-11 630 call trade
  filled at engine sequence 177. Old 585M contracts from the pre-enhancement ladder remain unbound
  ledger history; the new block is 685M. Tests: live-index ladder centering/minimum, frozen
  ladder, per-expiry shard/stream isolation, materialization idempotence, discovery anchor and
  quickstart rendering.
- **2026-12-11 — operator stops reconciling on its own status writes.** The CRD watches now keep a
  per-stream `metadata.generation` map and only wake the reconciler for spec changes, deletes or
  the initial sync; status-only updates no longer self-trigger. `OptionChainStatus.lastReconcileMs`
  was removed because it changed on every pass, making the operator's own status write a wake-up
  source. On the 26-contract lab the operator went from ~189m CPU and 27 reconciles/10s to ~1m and
  the 5s resync cadence. The 146-contract/384-workload expansion briefly raised idle CPU to ~61m
  because every resync applied all objects and reconnected to all 438 engine probe endpoints. An
  apply cache (only changed objects; periodic full apply every 5 min), one shared keep-alive HTTP
  probe pool and a 60s quickstart resync brought the measured idle average from ~41m (30s resync)
  to ~15.5m with 2 reconciles/120s, while `status.chain` stayed 146/146 and idle resyncs reported
  `desired_objects=384 applied=0`. Spec changes still wake the operator immediately through the CRD
  watches. Tests: apply-cache skip/eviction, generation-filter status update and stable
  chain-status projection. Deployed as `matchengine-k8s-control-plane:operator-cache3` with
  `--resync-seconds 60` in the quickstart manifest.
- **2026-12-11 — quickstart daily-chain experience profile (26 contracts/4 expiries).** The
  checked-in `quickstart/platform.yaml` now enables three daily dates at one 650 strike each
  (`openTime: "00:00"`, `liveExpiries: 3`, `eachSide: 0`, `firstContractId: 500000000`) under
  `packing.maxProcessesPerPod: 64`. The operator materialized 12-11, 12-14 and 12-15 alongside the
  20 static 2026-12-25 contracts: 26 contracts/4 expiries, `status.chain` 26/26 ready and
  `ChainReady=True`, with 26 engine children per pod on the three ready supervisor pods (78
  processes total) and zero child restarts. Only 12-11 was `Trading`; 12-14/12-15 stayed `Listed`
  behind their `openTs` gate.
  Generated `OptionContractBinding.engineId` is `0` (a valid BFF leader hint and the
  dispatcher/ingestor cursor namespace), while the replicated `target`/`contract` ids carry routing
  identity; the generated BFF targets resolved through `<system>-options-targets`, and a 12-11 650
  call buy bound at engine sequence 0. The discovery-only market-data service was restarted once to
  drop stale symbol ids from the earlier 30-contract block; it then served 26/26 live symbols, and
  the pricer quoted 26/26 contracts. The terminal, ledger and BFF ran the `0.0.35` images; the
  terminal was rolled from `0.0.34` to `0.0.35`. No code changed in this pass; the manifest and
  evidence are the source of the counts.
- **2026-12-11 — #56 daily options expiry and next-date chain rotation (complete).** D1b added
  `status.chain` (revision, next listing, per-expiry ready/phase) and the
  `ListingPartial`/`ChainReady`/`SettlementPending` gate over engine/market-data/ledger/worker
  observations, the `<cell>-pricer` projection and the `previous_close` `previousCloseUrl` source.
  D2 added the ledger bootstrap hot reload (128-command batches), the atomic BFF dynamic target
  merge, dispatcher/ingestor target-file reconciliation and the rendered `<cell>-targets` /
  `<system>-options-targets` projections. D3 added ledger-aware settlement phases (no false
  `Settled`), a multi-shape settlement adapter (`{price}`, `{close}`, kline arrays), retention-gated
  CR/binding retirement and the supervisor `--data-retention-days` data-dir prune. R1 bounds the
  ledger's terminal state (10k contracts, 500k settlement records, 100k decisions/transfers, 1,024
  insurance pools) with deterministic sorted-key pruning; R2 ignores stale/terminal checkpoint
  marks; R3 archives pruned rows to `--archive-dir` JSONL; R4 guards the reduce-only fill race. The
  quickstart lab (images `0.0.35`) reached `status.chain` **40/40 ready, revision 23** and a BFF
  chain of **40 contracts / 11 expiries**; `scripts/options-daily-rotation.sh live` raised
  `liveExpiries` from 2 to 10 with **no pod restart or UID change** (engine 3×0, ledger/workers 0,
  BFF 0, manager/operator 0; the bridge and pricer kept their pre-existing counts of 1), and a buy on the
  operator-rendered dynamic target `qqq-650c` bound at engine sequence 2 (`state=open`,
  `held=100`). Tests: planner/materializer, readiness/revision, dynamic target files, 30-day
  deterministic rotation, retention caps/archive, mark filtering, reduce-only guard, settlement
  adapter, retirement predicate and the supervisor data-retention case. Design and evidence:
  [`docs/options/OPTIONS_DAILY_EXPIRY.md`](./docs/options/OPTIONS_DAILY_EXPIRY.md).
- **2026-12-11 — TODO cleanup.** Removed the completed active sections for #45, #47 D0–D3, #48,
  #49a/#49b, #50a/#50b, #51/#52, #55 and #56 R0/D0/D1a, plus the finished perp performance audit;
  their detailed entries remain in the 2026-12-03 through 2026-12-11 History entries and git
  history. The active roadmap now keeps only open follow-ups: #47 D4, #50c, #53, #54 S3–S5,
  #56 D1b–D4/R1–R4 (completed later on 2026-12-11) and the platform/backlog items. No code
  changes.
- **2026-12-11 — #56 D1a daily-chain materialization.** Added deterministic supervisor slot/HTTP
  port allocation to the planner (date ring × ladder, capacity/occupied-slot checks) and a pure
  `options_chain::materialize` that builds the expiry, series, symbol, deployment and route CRs,
  verifies immutable terms, appends the binding union and reports conflicts. The operator applies
  the generated objects with chain labels, patches the service bindings and reloads the catalog in
  the same reconcile; materialization failures skip that service instead of pruning it. `openTs`
  now flows through `OptionExpiry`/`BootstrapContract` (future dates bootstrap `Listed`), the
  expiry worker accepts `--open-ts` and promotes at the open, the operator phase reports `Listed`,
  and the one-expiry-per-supervisor guard is removed. Tests: planner slots/ports, idempotent
  materialization, two live dates in one shard, slot/capacity/underlying conflicts, bootstrap and
  worker openTs promotion. The live ledger/pricer/BFF projections and readiness gate (D1b) and
  zero-restart pickup (D2) remain.
- **2026-12-11 — #49c WebSocket design.** Wrote
  [`OPTIONS_WEBSOCKETS.md`](./docs/options/OPTIONS_WEBSOCKETS.md). The design keeps the existing
  deployment count: the options ledger adds an ordered `StreamUserEvents` feed derived from its
  apply loop plus a one-call `GetUserOverview`; the BFF adds an `OptionsWsHub`, a NATS JetStream KV listen-key
  store and the Binance event projector; market-data adds `/market/stream` and
  `/public/stream` aliases plus an options mark/symbol projection; the terminal adds a
  private-stream hook with the current 1 s polls as fallback. A JetStream KV bucket on the existing NATS
  deployment (JetStream enabled) and WebSocket ingress/nginx routes are the only new infrastructure
  pieces. Slices
  49c-1 (public aliases) through 49c-5 (HA/soak); public OI/ticker and one-active-key semantics are
  explicit later decisions. The 49c-1/49c-2 implementation is recorded in the entry above.
- **2026-12-11 — #56 R0/D0 deployed to the OrbStack quickstart.** Built the control-plane and
  options-ledger `0.0.34` images (unchanged quickstart images re-tagged to the same version) and
  rolled the `match-quickstart` manager/operator and options cell only, leaving the other products
  on their existing pods. The single-voter options ledger replayed its WAL, trimmed the closed
  position (digest counts `positions` 2→1), stayed `Ready 1/1` with 20 contracts and
  `discoveryReady=true`, and the static chain still serves 20 contracts through
  `/options/v1/chain`. `GET /api/v1/option-ledger-services/quick-options-ledger/plan?anchor=630.35`
  returns 200 with the Dec 11/Dec 14 dates, deterministic 650-call IDs and
  `capacity_exceeded` (20 live + 36 planned vs `maxProcessesPerPod: 20`) without writing. The
  quickstart manifests now pin `0.0.34`, add the `listing` block and the generated-kind
  `create/delete` RBAC rule. D1–D4 remain; the lab shard must grow before a two-date plan can fit.
- **2026-12-11 — #56 audit hardening.** Reviewed R0/D0 line by line. Fixed: `Settled`/`Delisted`
  now reject live orders as well as open positions; a stale target gate cannot be recreated after
  delist; a zero-size position with residual margin now fails `validate` instead of lingering as
  unclaimed `held`; the planner rejects non-positive anchors, impossible dates, invalid underlying
  names, oversized live-expiry/lead/each-side policies, and reports a missing placement shard.
  Settlement (`Settling`) now refuses even reduce-only orders, `SettleExpiryBatch` refuses to
  start/continue with a live order, and liquidation is refused from `Settling` onward, so no
  order or forced close can race settlement pages. Learner snapshot install now applies the same
  closed-position trim as a local restart. New tests cover
  the order guards, post-delist gate write, dust validation, settlement-start refusal, planner
  caps/date checks and the shard-missing API conflict. Residual finding tracked as **#56/R4**: a
  reduce-only order can still open the opposite side if another order closes the position before
  its fill. `cargo test --locked`, Clippy and fmt pass for both crates.
- **2026-12-11 — options daily-chain schema and read-only planner (#56/D0).** Added the additive
  `OptionLedgerService.spec.listing` block (underlying, session/calendar, strike ladder, contract
  terms, settlement, placement, retention), `status.chain` and
  `OrderSystem.spec.optionsDiscovery`; existing CRs serialize unchanged and a listing-enabled
  cell may start with no contracts. The pure planner in
  `k8s_control_plane/src/options_plan.rs` resolves UTC/`America/New_York` civil time with US DST,
  holidays and early closes, applies `listingLeadTradingDays`, rounds/dedupes the anchored strike
  ladder, derives deterministic contract/target/symbol ids
  (`firstContractId + dayIndex*block + strikeIndex*2 + rightBit`) and reports binding, overflow,
  series and shard-capacity conflicts. `GET
  /api/v1/option-ledger-services/{name}/plan?nowMs=&anchor=&underlying=` previews the plan and
  writes nothing, and the operator RBAC now grants `create/delete` on the five generated catalog
  kinds. Tests cover the worked 650-call id (185200908), exact DST/UTC instants, holiday and
  early-close listing shifts, zero lead, rounding/limits, the invalid-schedule matrix, capacity
  boundaries, idempotent bindings, exact next-listing/due times and the no-write API path with
  anchor/underlying overrides and 404. `cargo test --locked`, Clippy and fmt pass.
- **2026-12-11 — options ledger R0 dead-state removal (#56/R0).** Implemented the retention
  first slice from [`OPTIONS_DAILY_EXPIRY.md`](./docs/options/OPTIONS_DAILY_EXPIRY.md) §13. A full
  close, liquidation or settlement now deletes the position and its per-user index entry instead
  of retaining a zero-size `Closed` row (margin dust is kept so `validate` still fails loudly).
  Settlement completion removes `settlement_cursor`; delist removes `target_status` and
  `reduce_reserved` but keeps `engine_cursors` until terminal pruning. `trim_terminal_on_load`
  converges an older snapshot. Terminal transitions are now fail-closed: `Settled` requires a
  replicated settlement record and no open positions, `Delisted` only follows `Settled` with no
  open positions, a delisted contract never regresses, and a duplicate `SettleExpiryBatch` is an
  idempotent `done`. A late fill for a settled/delisted contract and a target-status write for a
  pruned target are ignored. No wire command or snapshot shape changed; replay semantics did, so
  every options voter must run the same release or the group must be stopped. New coverage:
  `state::tests` full-close/trim/delist/late-fill/old-snapshot-hash/unknown-target cases, an
  `options_e2e` full-close read/snapshot round trip (positions page and `contract_risk`) and the
  delisted settlement replay. `cargo test --locked`, Clippy and fmt pass.
- **2026-12-11 — options liquidation review and daily-expiry design.** Audited
  `OptionState::liquidate_position` and the `options-risk` worker against the documented
  insurance/shortfall waterfall; extended the e2e liquidation test with long-position,
  stale-epoch, wrong-position-sequence and out-of-band-price guards, added a
  cancel-working-orders-before-liquidation worker test, and verified a live forced close (margin
  release, fee, insurance draw, recorded shortfall, frozen decision persisted through a pricer
  restart). The audit found the documented `liquidation_penalty` is never charged; recorded it as
  P1 **#50c** (no policy currently sets a nonzero value). Wrote
  [`OPTIONS_DAILY_EXPIRY.md`](./docs/options/OPTIONS_DAILY_EXPIRY.md): a daily listing/next-date
  workflow planned inside the existing Lease-elected `match-operator`, one long-lived packed
  supervisor shard, deterministic IDs, zero-restart pickup, fail-closed readiness/settlement and a
  ledger retention audit with bounded-terminal-state slices. Merged the implementation plan into
  the ranked queue as P1 **#56** (D0–D4, R0–R3), then placed R0/D0–D2 at rank 9 ahead of the
  `LiveContract` billboard (#53a) and D3–D4 after #53a/#54-S3, because the billboard is a read
  model and daily rotation is its producer. No new Kubernetes workload or CRD, and no
  production code change beyond the liquidation guard tests.
- **2026-12-10 — roadmap priority review.** Added the P0–P3 rubric, aligned parent/child priorities,
  made untagged P1 pieces explicit, moved the deferred gateway (#12) to P2 (P1 on its trigger),
  marked #53a implementation-ready, set #54 S4/S5 to P2 after S3, and clarified that P0/P1
  security/feed/rollout gates run before the options close-out while options remains the top
  product track. No code changes.

- **2026-12-10 — options integration coverage (#55a–#55j).** Added end-to-end tests for reduce-only
  side/reservation gates (`options_e2e`), nonzero maker/taker/settlement fees and partial fills,
  policy caps/stale epoch/max margin/open-interest and bridge-backed gates, OTM/empty-contract
  settlement, worker delist/source-failure/replica-price adoption, engine rejection and
  superseded-amend/cancel-after-fill races (`options_pipeline`), expired-cursor close-only, a
  pending-outbox claim after a leader kill and late-learner snapshot install (`options_ha`), the
  terminal-facing native BFF reads and the remaining eapi order/OI/bill/exercise endpoints.
  Production fixes found by these tests: a wrong-side reduce-only order is now refused, open
  interest counts the larger side instead of double-counting matched longs and shorts, a late amend
  cannot rewrite an already-filled order, and the perp console serializes `u128` order IDs as
  strings. The pricer now has HTTP-source quorum and checkpoint-outage tests plus a NATS publish
  test; the market-data mark NATS test runs against an in-test broker; the control plane checks the
  expiry-calendar boundaries and options alerts, and the terminal gained pure helper tests for deep
  links, tick snapping, reduce-only Close and Add margin. The HA suite now also proves quorum-loss
  fail-closed writes and truncation of an isolated leader’s uncommitted tail on rejoin.

- **2026-12-09 — options family supervisor, discovery gate and listing lifecycle (#51b/#51c).**
  The operator now derives one `MarketDataRegistration` per option contract, keeps a
  discovery-only market-data service at one replica, supports a shard-pinned dynamic NATS
  prefix/stream base, validates `DiscoveryRegistered`/`DiscoveryReady` in
  `OptionLedgerService.status`, observes dynamically discovered symbols when the service has no
  static symbol list (so a discovery-only `MarketDataService` reports `Ready` instead of
  `feed not ready`), filters StatefulSet-owned pods for one-at-a-time voter rolls, and keeps
  worker pods out of the voter Service selector. `OptionExpiry`/`OptionSeries` status moves
  through `Trading → CloseOnly → Expired → Settling → Settled → Delisted`, with
  `OptionLedgerService.status.listings`. The options-ledger status adds contract-state counters,
  Prometheus adds `OptionsContractCloseOnly`/`OptionsContractUnsettled`, and option-ledger PVCs
  carry the selector labels used by `backup --kind option-ledger`. Live OrbStack validation:
  3/3 voters ready, the discovery-only market-data service reporting `Ready`, dynamic symbol `1/1`
  ready, registration recreate, voter restart, pause/resume, `Trading`/`CloseOnly`/`Settled`
  calendar statuses, a checksum-verified crd-only option backup (52 objects) and the five options
  Prometheus alerts. The chain-first terminal also placed an order through the live options cell.
- **2026-12-09 — options terminal polish (#52c).** Added the chain/chart workspace tabs, a
  contract candle chart and a live underlying-price line sampled from the pricer mark, a
  WebSocket contract book/tape (`/mdopt/ws`) with public BFF `/eapi/v1/depth|trades` fallback,
  and selected-row BBO patching. The chain is now windowed with a sticky header/strike column and
  ATM auto-scroll; a 500-strike surface updating each second stayed under the long-task threshold.
  The ticket gained an add-margin/collateral panel backed by the options-ledger bridge and the
  BFF `wallet_transfer` options branch, the Positions tab computes per-position leverage and
  offers Add margin, and the <768 px layout uses a floating Trade button plus a bottom sheet.
  The options ledger gained the read-only `risk_checkpoint:<underlying>` key (no wire/snapshot
  change) and the BFF mark fallback now uses its underlying price/`underlyingTsMs` when no pricer
  is configured, so the ledger-only QQQ cell drives the underlying tab. Live images: options
  ledger `arm64-v3`, BFF `arm64-v49`, terminal `arm64-v52`. `npm run build`, both Rust suites and
  the live QQQ/USD cell validate the slice.
- **2026-12-09 — chain-first options terminal (#52a/#52b).** Added the **Options** page to the
  React terminal: underlying/ATM-IV strip, expiry tabs, Around-ATM/strike-range filters, a
  two-sided call/put chain with ATM marker and tradeable-contract filtering, a contract/mark strip,
  Buy and Sell/Write limit ticket with TIF/post-only/reduce-only, margin mode/leverage,
  debounced `margin_quote`, account health, expiry payoff, durable 202 intent polling and
  positions/open orders/order history/exercise/settlement/transactions panels. Close pre-fills a
  reduce-only opposite side; cancel writes a replicated intent. The page is deep-linkable
  (`?view=options&underlying=…&expiry=…&contract=…`), nginx/Vite proxy `/options/v1/*`, and the BFF
  mark payload adds `underlyingPrice`/`underlyingTsMs`/`healthy`. At this point #52c (chart/book,
  500-strike virtualization, mobile sheet and the live QQQ/USD walkthrough) remained; it landed in
  the next entry.
- **2026-12-09 — options control-plane CRDs and `OptionLedgerService` (#51a).** Added
  `OptionUnderlying`, `OptionExpiry`, `OptionSeries`, `OptionsRiskPolicy` and
  `OptionLedgerService` to the `matching.io/v1` catalog (15 catalog CRDs), CRD YAML, RBAC, store,
  backup object export and manager API/GUI. The renderer resolves each `OptionSeries` through its
  expiry/underlying and a dedicated `TradingSymbol`/`SymbolShard`, validates unique
  contract/target/series and active single-symbol shards, writes `contracts.json` and
  `risk-policy.json`, and renders the options-ledger StatefulSet/Services/PDB/NetworkPolicy plus
  dispatcher/ingestor/bridge and per-contract expiry/risk workers. `options-ledger` gained
  `--bootstrap-risk-policy` and `bootstrap::BootstrapRiskPolicy`; `backup --kind option-ledger`
  selects the new cell labels. The manager exposes list/create/edit/delete/scale/upgrade/rollback,
  detail/manifests and `GET /api/v1/images?optionLedgerService=...`; the GUI has an **options**
  view. `deploy/options-qqq.yaml` is the QQQ/USD reference cell. Tests: renderer structure and
  reference-manifest parsing, CRD/catalog/backup selectors, API create/scale/upgrade/rollback and
  the GUI view; `k8s_control_plane` has 284 library tests and 8 CLI tests passing. At this point
  #51b (live family init/readiness, discovery-ready gate and drain/restart) and #51c
  (listing/expiry lifecycle statuses and alerts) remained; both landed in the next entry.
- **2026-12-09 — options expiry and risk-close workers (#50).** Added `options_ledger/src/expiry.rs`
  and the `options-expiry` binary: close-only cutoff, expiry halt, working-order cancellation,
  source-quorum settlement price with exact evidence, paged `SettleExpiryBatch` and optional
  delisting, driven from replicated contract status/settlement so a restart at any phase is
  idempotent. Added `src/risk_close.rs` and the `options-risk` binary: bounded `positions_page`
  sweep, current checkpoint-stress account health, stale-mark skip, working-order cancellation and
  a deterministic `LiquidateOptionPosition` decision. The ledger gained the frozen
  `OptionLiquidation` decision log, the `LiquidateOptionPosition` command, mark-to-market short PnL
  in `OptionAccountRisk`, an account-level close-only gate for new short risk, `positions_page` /
  `open_orders_by_contract` / liquidation reads, and the insurance/shortfall forced-close
  waterfall. The full-fill `filled_volume` terminal bug remains fixed; **wire and snapshot are now
  v2** (all options voters must upgrade together). Tests: `tests/workers.rs` covers close-only →
  halt/cancel → settlement across worker restarts and the stale-mark/one-shot risk close;
  `options_e2e` covers the exact waterfall, replay idempotence and snapshot persistence;
  `options_ledger` now has 41 library tests and 63 total tests. Docs/TODO/AGENTS updated; no commit.
- **2026-12-09 — options BFF and Binance-compatible REST API (#49).** Added the `order_system`
  options target (`product: "options"`, `optionsLedgerAddr`, `optionsContract`, `optionsTarget`,
  `optionsPricerAddr`, `marketDataAddr`, `optionsUnderlying`) with `options_flow.rs` reserving
  premium/stress IM through `PlaceOptionIntent` and returning the durable `202` handoff;
  `options_api.rs` serves native `/options/v1` contract/chain/mark/order/state/account/position/
  margin/quote/settlement/cancel-all reads and `eapi.rs` serves the signed `/eapi/v1` REST subset
  (`exchangeInfo`, depth/trades/klines/ticker/mark/index/openInterest/exerciseHistory,
  marginAccount/account, position, order POST-DELETE-GET, openOrders, historyOrders, userTrades,
  batchOrders, allOpenOrders, allOpenOrdersByUnderlying, commission, exerciseRecord, bill and
  listenKey) with HMAC-SHA256 auth, `recvWindow`, typed Binance errors and a per-minute
  request-weight budget (`X-MBX-USED-WEIGHT-1M`, `429` + `Retry-After`). Kline history delegates to
  the market-data service; mark/index use the pricer; depth/trades/ticker are projected from the
  engine's replicated book/event window. The options ledger gained a derived per-user order index
  (`orders:<user>:<limit>`, `open_orders:<user>:<limit>`) and JSON-safe 128-bit id strings (postcard
  unchanged). Fixed a full-fill accounting bug: the terminal transition re-read the pre-increment
  order and reset `filled_volume` to zero; `fill_order` now persists the incremented copy first.
  `options_order_entry_test` drives the real ledger → dispatcher → engine → ingestor round trip
  (sell→buy fill preserves premium/IM, a rejected amend keeps its hold, native and signed Binance
  routes agree); `order_system` has 93 tests passing. Remaining: #49c private user-data WebSocket;
  public `/market`/`/public` stream aliases belong to the market-data service.
- **2026-12-09 — off-ledger options pricer/risk service (#48).** Added `options_ledger/src/pricing.rs`
  (European Black-Scholes, bisection IV with discounted no-arbitrage bounds, Greeks) and
  `src/risk.rs` (contract terms/quotes, mid → IV → mark/Greeks, the QQQ/USD stress grid
  `spot ×{1−20%,1−10%,1,1+10%,1+20%}` × `vol +{0,10}pt` × `T/{T−1d}`, raw per-contract stress
  IM/MM, checkpoint builder, chain/surface models, underlying quorum/outlier/staleness and move
  guards). The `options-pricer` binary reads underlying/quote files or HTTP sources, verifies each
  contract against the ledger, publishes `SetRiskCheckpoint` with a monotonic epoch (refreshed at
  least every `--checkpoint-refresh-ms`/risk-age window), publishes `<prefix>.mark.<underlying>` on
  NATS, and serves `/v1/chain` (sorted by expiry/right/strike, bounded 1–500 rows with
  offset), `/v1/surface`, `/v1/mark/{underlying}`, `/health`, `/ready` and `/metrics`. Bid/ask IV
  are solved separately and exposed on the chain; a rewritten contract file is reloaded and
  re-verified on the next tick; an optional `--risk-policy-file` publishes the replicated
  `OptionRiskPolicy` (5× standard / 8× market maker) before checkpoints; NATS reconnects after a
  failed publish. The Docker image builds/copies `options-pricer`. Tests: six pricing unit tests
  (reference values, parity, IV round-trip, finite-difference Greeks, expiry, impossible prices),
  nine risk tests (IV/bid/ask stress evaluation, puts and calls, deep OTM stress, quote
  validation/staleness, checkpoint, chain paging/surfaces, quorum/outliers, move guard), seven
  binary tests (contract/policy files, file snapshot/checkpoint, stale-quote skipping, move-guard
  confirmation, HTTP chain/mark/surface filters and contract-file hashing) and `tests/pricer.rs` (ledger
  `OptionState` margin-quote parity, market-maker 8× eligibility and the stale-short block).
  `cargo test --locked`, fmt and Clippy pass.

- **2026-12-09 — market-data dynamic symbol discovery D0–D3 (#47a–#47d).** Added
  `market_data_system/src/discovery.rs` and `discovery_k8s.rs`: a versioned registration document
  with fail-closed validation and quarantine reasons; watched-file, NATS
  `md.discovery.<cell>.announce/probe/status` and Kubernetes `MarketDataRegistration` CR transports
  (CRs live in etcd and are listed read-only through the API server); a mutable symbol map with
  live feed/runtime creation, per-symbol cancellation and global-stop propagation; discovered
  symbols in the WS catalogue, `/info`, `/ready`, `/metrics` and `GET /discovery/status`. Static
  `--symbol` behaviour is unchanged; a discovery-only deployment is allowed and becomes ready after
  its first accepted registration. Dynamic TDengine history uses
  `HistoryControl::AddSymbol/RemoveSymbol`: child tables, per-symbol Lease add/release, seeding from
  `bar_state`/latest rows, a `bar_gaps` notice for the discovery window and retired-symbol reads in
  `/klines`/`/bars`. The `market-data-register` binary writes the CR and gates activation on
  `ready`/`history_ready` across every listed instance (`--retire` waits for retirement). The
  manager exposes `GET /api/v1/market-data-services/{name}/symbols` and a **live symbols** console
  tab. `k8s_control_plane` adds the CRD, the `spec.discovery.k8s` renderer (flags, token, RBAC,
  API-server egress), the shared lab Role and the console view. Tests:
  `market_data_system/tests/discovery.rs` covers file add/ready/stream/retire and re-register,
  duplicate/wire-version/identity-change quarantine, generation restarts, malformed-file retention,
  static/discovered coexistence, disabled status, symbol-limit enforcement and the Kubernetes list
  path against a mock API server;
  `tests/history.rs` covers dynamic add/bar materialization/retire and a full discovery-file →
  feed → TDengine → `/klines` path including retired reads; the lease module tests cover dynamic
  lease add/release/reacquire; the discovery module tests stale/grace retirement and history-ack
  refresh; the CLI tests cover CR update/version preservation and ready/retire gate polling. D4
  (durable/HA registry and ready quorum) remains.

- **2026-12-09 — WebSocket aggregate tier and byte budget (#18b).** Added cap tests for connection
  and per-connection stream limits and a large-frame test; extended `ws_soak` with configurable
  connection/subscription/queue limits, connect retry/stagger, service lifetime and chunked
  subscriptions. Results: 4,096 connections × 4 streams = 16,384 subscriptions, 1,141,186 frames,
  0 rejects/errors, 1,593,128 B queue peak at 6.5 cores; 16 × 1,024 = 16,384 subscriptions, 87,665
  frames, 425,184 B queue peak at 1.6 cores. 200-level depth frame 12,278 B; combined envelope
  12,317 B. The 4,096 × 1,024 product remains rejected by the 16,384 receiver budget. Recorded in
  [`docs/PERFORMANCE.md`](./docs/PERFORMANCE.md#websocket-aggregate-tier-and-frame-byte-budget-18b-2026-12-09);
  the large-frame aggregate and slow-consumer `1013` stress follow-ups were closed by #18a on
  2026-12-15.

- **2026-12-09 — 1M-account gRPC soak (#41d).** Added `ledger/benches/grpc_accounts.rs` (feature
  `bench-support`), which restores the 1M-user / 2M-account-row / 1M-hold fixture into a fresh
  one-voter ledger and measures the gRPC read/write paths. Results: 1M `GetAccount` reads at
  p50 42.25 µs/p99 139.58 µs (one client, ~19.1k RPS) and p50 255.75 µs/p99 456.83 µs (eight
  clients, ~30.3k RPS); 100k sequential `Deposit` writes at p50 98-104 µs/p99 318-394 µs
  (~8.1k RPS). Snapshot 55.2 MiB; startup 0.57-0.95 s. Recorded in
  [`docs/ORDER_SYSTEM_BENCH.md`](./docs/ORDER_SYSTEM_BENCH.md#1m-account-ledger-grpc-soak-41d-2026-12-09).

- **2026-12-09 — 1M-account restart and soak (#43d).** Added `ledger/benches/accounts.rs` (feature
  `bench-support`) and `LedgerStateMachine` benchmark helpers. The fixture creates 1,000,000 users,
  2,000,001 account rows, 1,000,000 holds and 2,000,000 applied commands, then writes a canonical
  snapshot, drops the state, and reopens it through `LedgerStateMachine::open` before a read/write
  soak. Results: 55.2 MiB snapshot, 287–363 ms encode+write+fsync, **381.8–420.8 ms restart**
  (read+CRC+decode+validate), 200k reads at p50 208 ns/p99 375–459 ns and 200k reserve/release
  writes at p50 208 ns/p99 459–625 ns; peak RSS 786 MiB after setup, 924–927 MiB during snapshot,
  and 1,025–1,177 MiB after restart. Post-restart/post-soak state is unchanged. Recorded in
  [`docs/PERFORMANCE.md`](./docs/PERFORMANCE.md#ledger-1m-account-restart-and-soak-43d).

- **2026-12-08 — allocation-bounded console/read paths (#43b).** Added the 200-row read family:
  newest-first `orderbook_orders_page`/`..._by_owner`, stop pages, best-price
  `orderbook_bids`/`orderbook_asks`, `orderbook_order:<sequence>` for ownership checks,
  `orderbook_counts`, and the existing capped `orderbook_depth:N`. Each page clones at most 200
  orders; the full legacy reads remain diagnostic-only. The order BFF now fetches per-user pages
  for `/demo/api/state` (cache capped at 256 user/depth views) and side pages for
  `/demo/api/book` instead of cloning the full book; cancel/amend ownership uses the single-order
  read. `p0_bench read-page` on the 100k-order fixture measured p50 11.95 ms / p99 16.38 ms and
  308,766 bytes/poll for six bounded reads versus a 4.8 MB full response and 1.49 GiB peak RSS.
  The 1M-account fixture/soak followed as #43d (completed 2026-12-09); the engine page test covers
  a 500-order book.

- **2026-12-08 — perp router/ingestor scale (#46p).** `PerpIngestorSet` and `RouterSet` now run one
  tick loop per target behind a shared `--max-inflight` semaphore, so one target in its 5 s unbound
  grace holds one permit instead of stalling the 256-target chunk. The router honors
  `--page-limit` up to 1,000 (the 64-page clamp is gone), applies independent cells with
  `--cell-concurrency` (default 16), and reads one `bindings_page:<after>:<limit>` per cell to get
  both the retained binding page and its replicated watermark; local sequence→cell entries at or
  below the watermark are pruned in per-cell append order. `ApplyPerpEvents` carries
  `Arc<Vec<PerpEvent>>` and the single-cell ingestor builds one command per page, so unbound
  retries reuse the page; the postcard sequence shape is unchanged and a compatibility test pins
  it. Tests: the 100-target × 500-event routing fixture reports sub-millisecond p99 (about
  0.3–0.4 ms) at both 1 and 10 cells, and a 250 ms stalled target no longer delays later targets.
  All perp tests, clippy and fmt pass.

- **2026-12-08 — rollout invariants and acceptance automation (#11).** Extracted the shard rollout
  candidate decision from `rollout_shards` into the pure `decide_shard_rollout` over a
  `RolloutPod` view. Unit tests pin the terminating-pod gate, replacement-ready gate (with the
  new-container exception), non-running → non-leader → leader ordering, unsafe-pod skip without
  ending the roll, and the release-block/empty-stale cases. The acceptance harness now prunes the
  acceptance feed groups the manager adds to every market-data service during cleanup, probes the
  NATS MarketDataService through a Service port-forward (so the distroless history image does not
  need `curl`), sizes acceptance processes at 32Mi/25m for a shared single-node lab, and defaults to
  the current engine/history images. Added `.github/workflows/operator-acceptance.yml`, a nightly
  (and manual) `render` + full-matrix run on a self-hosted OrbStack runner. Live on OrbStack:
  `render` passed, and the full nine-phase matrix passed in 705s on `operator-v141`/engine
  `k8s-nats-arm64-v12` after the two harness fixes; all paused demo services were restored.

- **2026-12-08 — live 202-handoff and ledger zero-sum probe (#37c).** Added the `ledger-probe`
  binary and the per-request `wait_ms` placement override. The probe places a tiny far-from-market
  `eurusd` buy through the BFF with `wait_ms: 0` (the immediate 202 handoff), polls the durable
  intent until open, cancels it, and sums every user plus internal/clearing account row from
  `ledger-ha-console` to assert `Σ user + clearing = 0` per asset. It exposes
  `ledger_probe_handoff_ok`, `ledger_probe_zero_sum_ok`, `ledger_probe_asset_imbalance{asset}`,
  `ledger_probe_handoff_latency_ms`, `ledger_probe_last_run_timestamp_seconds` and related counters;
  `/live` is liveness and `/health` fails readiness until both checks pass. The
  `deploy/ledger-probe.yaml` Deployment/Service runs in `match-observability`, the `ledger-probe`
  Prometheus job scrapes it, and `LedgerProbeDown` (2 m), `LedgerHandoffProbeFailed` (5 m),
  `LedgerClearingImbalance` (1 m) and `LedgerProbeStale` (5 m) alert on failures. The
  ledger-order-entry test forces the positive timeout branch with `wait_ms: 50` and the dispatcher
  stopped. Live OrbStack: BFF `arm64-v45`, probe `arm64-v48`, handoff 202 + bind in 5 ms with the
  cancel verified, seven assets all zero, Prometheus target `up`, and the four new alerts loaded; a
  bad BFF/console `--once` run exits 1 with `handoffOk`/`zeroSumOk` false.

- **2026-12-08 — perp status/metrics, HTTP probes and SIGTERM drain (#46o).** `perp-ledger
  --status-addr` (env `PERP_STATUS_ADDR`) now serves read-only `/health`, `/ready` and `/metrics`:
  Raft term/log/local-and-cluster-committed/applied/snapshot/purged/leader/voters, quorum-ack and
  leader-contact age, state `seq`, accounts/holds/instruments/positions/orders/conditionals/
  decisions/bindings, pending outbox/leases, funding sweeps, insurance pools, liquidations, bridge
  pending/complete/failed, and the `SUBMIT_*`/`AWAIT_PENDING_*` counters. `/ready` requires a running
  core, a known leader and an applied state machine, so a leaderless or stopped node returns 503.
  Every perp binary now drains on SIGTERM as well as SIGINT; `perp-ledger` bounds the status/API/
  Raft-transport waits and logs its drain time. The renderer adds the status port (`apiPort + 2`),
  HTTP startup/readiness/liveness probes, Prometheus scrape annotations and the observability
  NetworkPolicy rule; the `match-perp-ledger` Prometheus job and six provisioned Grafana panels
  cover leader/readiness, pending outbox, positions, bridge pending, submit rate and state/outbox.
  The BFF read path already carries the client's observed sequence as `min_seq`, so the old
  `min_seq: 0` note was stale. Evidence: `perp_ledger/tests/status.rs` (health/ready/metrics,
  stopped-node 503, real-binary SIGTERM) and the renderer probe/annotation test. Live on OrbStack:
  operator `v141` rolled the three voters to `arm64-v23`; all three `/health` and `/ready` returned
  200, Prometheus scraped all three `up`, a follower delete logged `perp-ledger stopped in 252ms
  (raft 0ms)`, the replacement was Ready in 2s, and the v23 roll completed in ~31s. #46p is now
  complete; #46g product depth is the next perp slice.

- **2026-12-08 — perp HA stale-redirect fallback.** CI's `perp_ha` runs failed at the first write
  after a three-voter leader kill with a metadata-less `FailedPrecondition: not leader`. The cause
  was the client's one-shot redirect: a cached or hinted leader could lose leadership between the
  hint and the follow-up call, and `PerpLedgerClient::with_leader` returned that rejection instead
  of retrying the member set. It now clears the stale cache, falls back to the configured members,
  and retries both `FailedPrecondition` and transport errors for a 5 s election window with
  25→800 ms backoff. `cargo test --test perp_ha` passed 12 consecutive local runs; `perp_router_ha`
  passed three.

- **2026-12-08 — per-target ingestor Lease/HPA closed (#37b) and top-10 re-rank.** The spot-ledger
  ingestor owns a Kubernetes `coordination.k8s.io/v1` Lease (`ledger/src/lease.rs`: acquire, renew,
  release and takeover tests) and `LeasedLedger` gates event reads/cursor writes on it; the renderer
  emits the per-ingestor ServiceAccount/Role/RoleBinding and HPA (`ingestorMaxReplicas` default 3,
  CPU `ingestorCpuPercent` default 70). The live #37d matrix replaced a deleted ingestor at cursor
  `9407:0` with zero duplicate engine calls. The CPU-driven HPA scale evidence stays under #39b.
  The 2026-12-08 re-rank promotes #46o (perp status/metrics/SIGTERM), #37c (live 202-timeout and
  clearing-balance probes), #14a, #11, #20a, #7a-#7c, #46p and #13a into the top 10.

- **2026-12-08 — backup/verify/restore drill for all three Raft services (#45d).** One portable
  node-directory bundle in `match_engine::store::backup` (`raft-backup
  create|verify|restore`) now covers the engine, spot ledger and perp ledger because all three
  share the `log/` + `snapshot/` layout. The bundle records SHA-256 for `backup.json` and every data
  file; verification requires `SHA256SUMS` to cover exactly the manifest and data tree, and restore
  re-verifies before copying into a missing/empty scratch directory. Each service exposes the same
  logical digest JSON (`{hash,seq,counts}`): engine `/read state_hash` (Blake3 over postcard
  `StateMachineData`), spot `GetStateDigest` RPC / `ledger-cli state-digest`, perp `state_hash` read
  / `perp-cli state-digest`. Drill tests stop a populated node, capture the digest, create/verify the
  bundle, restore into a scratch root, boot a new node and assert full digest equality:
  `backup_and_restore_preserve_the_engine_state_digest` (engine, also checks
  `orderbook_sequence`), `backup_and_restore_preserve_the_ledger_state_digest` (deposit + intent +
  quarantined outbox + engine cursor; accounts/holds/outbox/cursor/sequence) and
  `backup_and_restore_preserve_the_perp_state_digest` (instrument + collateral + intent;
  accounts/positions/outbox/sequence). The control-plane `backup` command accepts
  `--kind shard|ledger|perp-ledger`, selects PVCs by the renderer labels
  (`matching.io/shard`, `app.kubernetes.io/name=match-ledger|match-perp-ledger` +
  `app.kubernetes.io/instance`), records `--state-digest @source.json`, and
  `backup-verify --state-digest @restored.json` compares it after a scratch boot. The shard bundle
  format and drill attestation stay compatible; the lab has no CSI snapshot driver, so the
  executable evidence is the file-level drill. See `docs/RAFT_BACKUP_RESTORE.md`.

- **2026-12-07 — perp services performance audit baseline.** Measured on this host with
  `cargo bench --bench positions` (1M positions, 122.1 MiB fixture) and a live empty-cell
  dispatcher probe: fill apply p50 **0.79 µs**, 10k-position funding chunk **7.2–7.6 ms**, bounded
  liquidation query **10.4 µs/100**, full `PerpState` clone **180 ms**, canonical encode **~197 ms**,
  derived-index rebuild **404–425 ms**, per-user `positions_view` **10.5 ms**, and **139 replicated
  dispatcher entries in 5 s** while idle. The apply math was not the bottleneck; the follow-ups
  became #46h–#46p (entries below) and the #46g product-depth residual is P2. Numbers are
  single-host and exclude the audit-time one-voter `walSync: false` profile.
- **2026-12-07 — roadmap cleanup and top-10 re-rank.** Moved every completed row/piece out of
  the active roadmap into History: #14b/#14c, #37a/#37e/#37f, #39a/#39d/#39e,
  #41b/#41e/#41f/#41g, #43a, #45c/#45e/#45f/#45g, #46b–#46e and #46h–#46k. The ranked queue
  held ten rows at that point (#14a, #11, #7a, #37d, #46g, #46f, #41a, #7b, #20a, #7c);
  #46f was completed later the same day and left the queue; #46l was promoted into the vacancy.
  The #46o–#46p audit follow-ups were promoted in later rounds and #46p closed on 2026-12-08.

- **2026-12-07 — engine-order ADL, bankruptcy-price auction, 100k drill and latency SLO (#46f).**
  `perp-liquidator` now submits `StartLiquidationAuction`. The ledger validates the same
  mark/sequence/health/volume contract, then creates reduce-only engine ADL counterparties at the
  bankruptcy price from a derived `(instrument, position side)` leveraged-PnL index before the
  liquidation IOC; any residual is paired with an insurance-vault backstop order owned by
  `BACKSTOP_USER`. The counterparty foregone profit absorbs the deficit, so a matched auction
  settles at current equity with no insurance draw. The liquidator sweeps unfilled auction orders
  through `risk_orders` + `CancelPerpIntent` after `--risk-order-ttl-ms` (default 60 s), and
  `perp-cli` exposes `liquidate --auction`, `risk-orders` and `backstop`. The simple
  `StartLiquidation` path remains the compatibility/test fallback. Perp wire/snapshot are **v8**;
  v7 snapshots load and every voter plus the dispatcher/ingestor/workers/BFF must upgrade together. Evidence:
  `liquidation_auction_pairs_engine_adl_before_the_book` runs the full dispatcher/ingestor path;
  `state::tests` cover long/short ADL pairing, backstop funding/cancel and the vault fill. The
  100k drill accepts 50,000 mixed auction decisions plus 50,000 ADL orders in ~0.24-0.29 s
  (p99 ~12-18 µs), or 100,000 all-long decisions with no counterparties in ~0.25 s (p99 ~6 µs); `PERP_SLO_CHECK=1 cargo bench
  --bench positions -- --check` enforces p99 ≤ 50 µs and drain ≤ 2 s.

- **2026-12-08 — live #37d matrix on OrbStack (HTTP-write guard, leader kill, ingestor restart).**
  Rolled ledger `arm64-v45` (then `arm64-v46` with the reconcile scheme fix), BFF `arm64-v43` and
  operator `operator-v140`, then set
  `SymbolShard.spec.httpWrites: false` on the four ledger-enforced shards (`fx-eu-01`, `fx-sup-01`,
  `me-btcusdt`, `me-perp-btcusdt`). Every engine container carries `MATCHENGINE_HTTP_WRITES=0`;
  JSON `/write` returns `403` on all three `me-btcusdt` pods while gRPC order entry still commits.
  A BFF place/fill/cancel on `btcusdt` moved 0.04 BTC and released the exact remaining hold. A
  graceful `ledger-ha-1` delete and a hard `ledger-ha-2` force-delete both preserved in-flight
  `PlaceIntent`s (a 0.02 BTC fill and a new resting maker), with `ledger-cli reconcile` clean and
  zero BFF/dispatcher/ingestor restarts. Deleting `ledger-ha-ingestor-11` plus two engine voters
  exercised reconnect: the new ingestor resumed at cursor 9407:0, stalled and reconnected through
  quorum loss, applied a 0.01 BTC fill and advanced to 9411:0; the earlier image roll logged the
  initial `EventsStatus` retry attempts 1 and 2 before starting at the tail. The matrix also found
  that `ledger-cli reconcile --engine http://...` dropped the scheme in `raft_addr_from_http`; the
  helper now strips `http://`/`https://` and one trailing slash, with unit coverage; the v46 roll
  re-ran `reconcile --engine http://...` against the live cell and it reported clean.

- **2026-12-08 — perp HA client rides out a slow post-election leader (#46g).**
  `PerpLedgerClient::with_leader` extended the metadata-less `FailedPrecondition`/`not leader`
  retry from five fixed passes (~250 ms) to a 2 s deadline with 25→800 ms backoff, and
  `perp_ha::wait_leader` now requires the leader to observe itself before the test writes. This
  removes the CI flake where the first write after a three-voter leader kill reached the newly
  elected leader before it was writable; `cargo test --test perp_ha` passed ten consecutive local
  runs.

- **2026-12-08 — live three-voter perp HA and graceful leader kill (#46g).**
  Added `add_learner`, `change_membership`, `transfer_leader` and a local `cluster` read to
  `PerpLedgerClient` and `perp-cli`. Scaled the OrbStack perp ledger from one voter to three with
  `AddLearner`/`ChangeMembership`, verified the replicated membership on every pod, and rebuilt the
  cell fresh with `walSync: true`, `startAtOldest: false` and a matching fresh perp engine shard so
  no stale engine events hit the empty ledger. A **graceful** delete of the elected leader took the
  full 30 s PID-1 grace, the remaining voters elected a new leader, the replacement rejoined and
  became leader again, and the post-failover plus final smokes passed with `pending_outbox=0`,
  `holds=0` and no WAL errors. A force delete of a StatefulSet voter on the same local-path PVC is
  unsafe: the replacement starts before the old PID-1 process exits, two writers corrupt the WAL
  (`log record length changed`), so the lab uses graceful deletes. The live perp ledger is
  `arm64-v20` (wire 8, `walSync: true`, three voters) and the BFF is `arm64-v44`. Residual
  product-depth/scale: user-range shard routing, per-cell read budgets, D19 portfolio margin and
  compliance.

- **2026-12-08 — perp worker batching and publisher cadence (#46n).**
  `perp-funding` now defaults to a 10k-position chunk (the measured 10k chunk was 7.2-7.6 ms;
  the old 500 default made 2,000 entries per 1M-position epoch). `perp-liquidator` collects up
  to 128 `StartLiquidationAuction` decisions into one ledger `Batch` submission, reserving each
  decision's notional before the write and refunding it on a rejection, so the
  per-instrument/cell/notional caps stay exact. `trigger_once` batches up to 128
  `TriggerPerpConditional` commands per entry, caches one position read per user, and pages the
  triggerable sweep up to eight pages per pass. `perp-mark` splits the 1 s publisher from the
  trigger/checkpoint worker and the risk-snapshot task, so a slow ledger RPC or a
  256-conditional burst cannot delay the next mark tick. No wire/snapshot change. Evidence:
  the new 256-conditional pipeline test drains in two 128-command batches; the 100k-position drill
  reports decision p99 38.7 µs and drain 418.7 ms (limits 50 µs/2 s); the live v19 cell passed the
  smoke and published marks every second with `pending_outbox=0`.

- **2026-12-08 — perp ledger v18 recovery and stale cancel outbox (#46g).**
  The live perp cell was crash-looping on `arm64-v13` because operator v140 rendered
  `--snapshot-interval-ms`/`--max-snapshot-bytes`, which that image did not support. Built and
  applied `arm64-v14` (wire/snapshot 8), replayed the durable snapshot and restored
  `PerpLedgerService/perp-btcusdt` to Ready; the BFF smoke (deposit, limit/market fill, reduce-only
  close, withdraw) passed after a voter kill and force-delete/restart. The recovery check found a
  stuck Cancel outbox record with ~52M attempts: a full fill left `cancel_pending` set, the
  ingestor ignored a terminal `Rejected`, and the dispatcher ignored an engine
  `Rejected(OrderNotFound)`. Fixed all three (full fills retire Cancel/Amend records and release
  a pending amend's reserved delta, terminal rejections retire a pending cancel, terminal cancels
  are idempotent), added `perp-cli pending-outbox`/`order`/`cancel`, deployed `arm64-v19` and
  cleared the live record
  (`pending_outbox=0`, `outbox_leases=0`). `perp-mvp-k8s-smoke.sh` now accepts `PRICE`/`RUN_ID` so
  the smoke stays inside the live mark band and cannot reuse client keys. Remaining: live
  multi-voter scaling (`AddLearner`/`ChangeMembership`) and user-range/read budgets.

- **2026-12-08 — per-cell liquidation decision and notional budgets (#46g slice).**
  `perp-liquidator` keeps `--budget` as the per-instrument cap and adds `--cell-budget` for the
  whole scan plus `--notional-budget` for accepted quote notional. A rejected or illiquid
  candidate does not consume the notional budget; dry-run decisions do. The worker logs the
  per-scan decision/notional usage, and `notional_budget_is_optional_and_exact` covers the budget
  arithmetic.

- **2026-12-08 — dispatcher batch intent reads and concurrent target groups (#46m).**
  Added grpc `GetOrders` (1..=256 order ids, one state-lock acquisition) and used it for a claimed
  dispatcher page instead of one `GetOrder` per record. Engine `Batch` writes now run per target
  through `buffer_unordered(--target-concurrency, default 8)`; chunks for the same target remain
  sequential, so a dead target does not reorder that target's batches. A test with three
  accepted-but-silent targets and one live target binds the live order in one 5 s timeout instead
  of the ~15 s serial tail. `GetOrders` is an additive RPC; wire/snapshot versions are unchanged.

- **2026-12-08 — journaled batch apply removes the full-state clone (#41a).**
  `SettleBatch` and `ApplyEngineEvents` now apply in place with an undo journal of touched
  accounts, holds, orders, outbox records/leases, sequence bindings, terminal-index keys and
  seen-fill entries. Terminal/outbox pruning is deferred to commit, so a failed page rolls back
  every mutation without restoring arbitrary pruned history. A rollback test covers a terminal
  fill followed by an invalid event and asserts the canonical state and apply journal are clean;
  the new `apply_batch` bench at 445,002 orders/outbox allocates 15/12 allocations and 7.4/6.1 KiB
  for one `ApplyEngineEvents`/`SettleBatch` fill (~0.77-0.79 ms), replacing the ~1 GB clone.

- **2026-12-07 — per-user read path and BFF poll coalescing (#46l).**
  Added derived newest-first `(created_seq, id)` conditional and `(created_ms, id)` transfer
  indexes, rebuilt on snapshot load and pruned with the terminal windows. `GetUserState` returns
  account, positions, conditionals, transfers, mark and risk under one state lock in a single
  postcard RPC; `GetUserState` is additive (wire/snapshot stays v8). The BFF caches one user view
  for the 1 s poll interval and invalidates it when the client sees a newer ledger sequence, while
  `/state` now carries conditionals/transfers and the terminal's state poll no longer duplicates
  `/perp/positions`, `/wallet/transfers` or `/conditionals` (the wallet page uses the same state).
  At 1M positions `positions_view` measured ~2 µs, `user_state_view` sub-3 µs warm and 100
  sequential user-state polls ~70-90 µs (well under 1% of a one-second apply window); `/demo/api/wallet/transfers`
  returns the user's newest rows from the per-user index.

- **2026-12-07 — ingestor EventsStatus backoff and shard HTTP-write guard (#37d slice).**
  `GrpcEventSource::tail` retries the initial `EventsStatus` lookup with 100 ms → 2 s exponential
  backoff under `--events-status-timeout-ms` (default 10000), so a clearing ingestor started during
  an election or rolling Service does not exit. `SymbolShard.spec.httpWrites: false` renders
  `MATCHENGINE_HTTP_WRITES=0` on engine pods; the standalone perp shard sets it. Unit tests cover
  the retry helper, the renderer test covers the env, and `test_http_writes.rs` spawns the engine to
  prove HTTP Place is `403` while gRPC Place still commits.

- **2026-12-07 — cross-cell router survives a perp-cell leader kill (#46g slice).**
  `tests/perp_router_ha.rs` runs the D21 router over a single-voter maker cell and a three-voter
  taker cell, forces the router client to cache the taker leader through a follower redirect, then
  kills that leader after the taker binds. The router follows the new leader, applies both
  cross-cell clearing postings, continues with a second fill through the same client and leaves
  both cell cursors equal.

- **2026-12-07 — perp leader-aware client and three-voter leader-kill test (#46g slice).**
  `PerpLedgerClient` now caches a follower's `leader-addr` redirect, falls back across a member
  set (`connect_lazy_uris`), and sends the last applied sequence as `min_seq` so a lagging follower
  redirects instead of serving stale state. `tests/perp_ha.rs` starts three voters, kills the
  elected leader, and proves account reads, writes, `ClaimOutbox` and `SubmitBatch` continue
  through the new leader. A follower can briefly report `not leader` without leader metadata; the
  member loop retries the next voter.

- **2026-12-07 — bounded perp retention, dedupe and claims (#46i).** Terminal orders, conditionals
  and bridge transfers are capped at 100,000 each. Pruning an order removes its client key,
  engine-sequence binding, outbox records/leases and any shared triggered conditional; the highest
  pruned sequence is persisted as the snapshot **v7** `terminal_watermark`. v6 snapshots load
  through an explicit canonical shape and are pruned on open, so every perp voter must be upgraded
  together (the spot ledger is untouched). `seen_fills` is now a 262,144-event insertion ring plus a
  per-target cursor skip, and a derived per-target pending-outbox index serves claim/preview pages
  without collecting or sorting the whole outbox. Evidence: the new `benches/retention.rs` retains
  100k of 1M terminal orders (watermark 900k) and 262,144 of 1M seen fills, encoding 11.4 MiB;
  the retained reload is 26 ms while the 1M-cell upgrade load/trim is 0.85 s; a 100k pending backlog
  claims 128 records in 23.8 µs versus a 2.53 ms legacy scan/sort. `state::tests` cover the caps,
  client-key reuse after the window, the seen-fill ring and the v6 migration.

- **2026-12-07 — single-clone snapshots with time/cap policy (#46j).** `build_snapshot_inner` cloned
  the whole `PerpState` under the apply lock and then cloned it again before the blocking encoder;
  the second clone doubled snapshot CPU and peak memory. The state now moves into the encoder
  directly. The perp-ledger binary adds a periodic snapshot timer (`--snapshot-interval-ms`, default
  30 minutes, 0 disables; it skips nodes with no newly applied entries) and a configurable
  received-snapshot cap (`--max-snapshot-bytes`, default 256 MiB), exposed as
  `PerpLedgerService.spec.snapshotIntervalMs`/`maxSnapshotBytes` and passed to every voter. The
  1M-position bench now reports a 66 ms single clone (apply-lock hold), 190 ms canonical encode and a
  49.6 MiB body against the 256 MiB cap; a live 200 ms-interval probe wrote `snapshot/current.snap`
  after one applied instrument. The first clone remains the lock bound; COW/incremental snapshots are
  the next step if a lower stall is required. No wire/snapshot schema change.

- **2026-12-07 — idle dispatcher `AwaitPending` (#46k).** The perp dispatcher previously committed a
  replicated `ClaimOutbox` every 25 ms poll, even with an empty outbox (139 entries in a 5-second
  probe, roughly one snapshot per hour at 100k logs). `PerpLedgerClient::await_pending` now exposes
  the ledger's applied-sequence watch, and `PerpDispatcher` waits for a non-empty claimable preview
  before committing the lease (`--await-pending-ms`, default 1000, 0 disables; the server caps one
  wait at 5 s). An older ledger without the RPC disables the watch and falls back to the fixed poll.
  The dispatcher reports `await_waits`/`await_ready`/`await_timeouts`/`await_errors` at shutdown.
  Evidence: the same 5-second live probe now commits **0** entries (`await_waits=5`,
  `await_timeouts=4`), and `perp_e2e::idle_dispatcher_awaits_without_replicating_claims` runs three
  idle waits with an unchanged sequence, then places one intent and observes the watch wake the
  dispatcher and claim exactly one entry. No wire or snapshot change.

- **2026-12-07 — reduce-only reservation index (#46h).** Placement and amend previously called
  `reserved_reduce_volume`, which scanned every `OrderIntent` under the apply lock; because terminal
  orders are retained, the cost grew with lifetime orders (a comparable 1M-entry scan measures
  ~10.5 ms). The ledger now maintains a derived `reduce_reserved` map keyed by
  `(user, instrument, side)` over non-terminal reduce-only open volume. It is updated on place,
  conditional trigger, confirmed amend, fill and terminal, rebuilt on snapshot load and never
  serialized. Risk-increasing orders skip the reservation check entirely; reduce-only orders get an
  O(1) lookup with the amended order excluded. A rejected reduce-only fill is now validated before
  the order is mutated, so it cannot consume filled volume or change the reservation.
  `benches/reservations.rs` loads 1M orders and measures ~0.3 µs for a new reduce-only place and
  ~0.2 µs for an amend (200k: ~0.2/0.1 µs), i.e. no linear growth; `state::tests` cross-checks the index
  against the old scan after place/amend/fill/cancel/trigger and covers the atomic reject plus a late
  amend confirm after a full fill. No wire or snapshot change.

- **2026-12-07 — quarantined outbox bulk cleanup (#41e).** Terminal orders were already capped at
  100,000 by #43a, but a quarantined `Unknown` intent is non-terminal and held its full `OrderIntent`
  and hold forever; the only cleanup was a per-order console cancel or a cell wipe. The leader console
  now exposes `POST /console/api/ledger/prune-quarantined` (plus the **Prune** button in the ledger
  GUI): after the operator explicitly sets `engineAbsent: true`, it scans up to `maxOrders` (1..=10,000)
  unbound Submit quarantines, rejects them in batches of 128 via the existing `RejectOrder` command,
  releases their holds, and lets the terminal retention cap prune the rejected intents. The response
  returns `rejected`, `remainingUnbound`, `remainingBound` and `terminalOrders` so a script can loop
  until zero. Bound Submit/Cancel/Amend quarantines still require per-order rebind/cancel because the
  engine may hold the order. `/metrics` adds `ledger_outbox_quarantined_unbound` and
  `ledger_outbox_quarantined_bound`; `tests/status.rs` covers the refusal without `engineAbsent`, the
  bulk rejection, hold release and the rejected order view, and `state::tests` covers the terminal
  retry window. No wire or snapshot change: the action uses existing commands and state.

- **2026-12-07 — same-host follower redirect (#39e).** The ledger's Raft membership stores Raft
  addresses while the API/status listeners use separate ports. A follower redirect previously put
  the serving node's uniform API port on the leader's host, so a bare-metal 3-node cluster with API
  7100/7101/7102 and Raft 7200/7201/7202 redirected back to itself (`not leader`). Both ledgers now
  derive the leader API port as `raft_port - --api-port-offset`, defaulting to the local
  `raft - api` difference (1 Kubernetes 7101→7100, 100 for bare-metal 7200→7100; explicit 0 keeps the
  uniform fallback). The spot ledger console also derives the leader status port as
  `raft_port + --status-port-offset`, defaulting to the local status/Raft difference (1 Kubernetes,
  100 bare-metal 7200→7300).
  `cluster::same_host_follower_redirect_uses_per_node_api_ports` starts the same-host 3-voter layout,
  checks the raw redirect metadata names the leader's own API port, and proves `LedgerClient` follows
  it and commits. With offset 0 the test fails by advertising the follower's port. No wire or snapshot
  change; Kubernetes keeps the defaults.

- **2026-12-07 — ledger read-policy, group-commit and pipeline evidence (#39d/#41f/#41g).**
  `read_e2e` measured `read_index` at 6,419 reads/s (152/259 µs p50/p99) versus `local_lease`
  at 12,564 reads/s (78/97 µs) for leader reads, and follower reads at 5,856 versus 22,365
  reads/s; the binary defaults to `local_lease` with `read_index` as the documented clock-drift
  fallback. WAL group commit (`SubmitBatcher` plus `Raft::client_write_many`, up to 128
  commands per `Batch` entry and eight entries per write) measured 26.5–27.7k intents/s at
  C=512, 34.2k/s at C=1,024 and 46.8k/s at C=2,048 with every-append fsync, and `/metrics`
  exposes `ledger_submit_writes`/`_max_entries`/`_max_write_commands`. The applied-sequence
  watch cut in-process placement p50/p99 from ~41–43/47 ms to ~17–22/23–27 ms and fill p99
  from ~62–72 to ~42–46 ms; the first ingestor retry is 10 ms and the persistent event stream
  stays opt-in. See `docs/spot/LEDGER_PIPELINE_LATENCY.md`.

- **2026-12-07 — engine/ledger reconciliation (#45c).** Added the read-only `ListOrders` RPC
  (a compact `ReconcileOrder` projection with hold remaining), `ledger-cli reconcile --target
  <t> --engine <addr>`, and a pure deterministic `ledger::reconcile` report. It compares engine
  `orderbook_orders`/`orderbook_stops` with non-terminal intents by engine sequence, reporting
  orphan engine orders/stops, missing engine orders/stops, side/price/volume/stop/owner differences,
  hold mismatches and unbound intents; the CLI exits `1` when not clean. Tests cover a clean book,
  all seeded mismatch classes, deterministic JSON, the state projection and the follower redirect.
  The CLI reads the engine over the trusted gRPC API (port + 1000), so it also works inside a ledger
  pod whose NetworkPolicy admits engine gRPC but not engine HTTP. Live OrbStack check on target 12
  returned a clean report at `ledger_seq 98653`. Also fixed the ingestor standby busy-spin: a replica
  without the per-target Lease now sleeps for `idle_wait_ms` instead of returning immediately, which
  was burning ~430m CPU per standby pod; after rolling `arm64-v44` all six HPAs settled at one
  replica and ~1-4m CPU.

- **2026-12-07 — terminal-order retention cap (#43a).** The spot ledger now retains at most
  100,000 terminal orders. Terminal transitions feed a runtime `(updated_seq, order_id)` index;
  when it exceeds the cap by a 1,000-order slack batch, the oldest terminal orders are removed and
  their client-key, sequence and outbox bindings are dropped. The persisted `terminal_watermark`
  records the highest pruned sequence. Snapshot **v7** adds that field (v6/v5/v4 still load; a v6
  load prunes), `/metrics` exposes terminal count/watermark, and `state::tests` plus the v6 decoder
  test cover pruning, restart and migration. A retry after the retention window is a new intent;
  in-window retries still return the retained terminal order. Rolled `matchengine-ledger:arm64-v41`
  across the three-voter OrbStack cell; all voters are Ready and the leader's `current.snap` reports
  version 7 (`ledger_terminal_orders=48,847`, watermark 0 at that point).

- **2026-12-07 — `/events` long-poll admission (#14b).** Added a separate per-node
  `AdmissionControl` for `/events` long-polls (`--max-inflight-event-waits`, env
  `MATCHENGINE_MAX_INFLIGHT_EVENT_WAITS`, default 1024, 0 disables). Excess waiters get `429`;
  non-waiting pages never take a slot. `GET /events/admission` reports limit/in-flight/peak/
  admitted/rejected. The cluster test uses a one-slot node, proves the second waiter is rejected,
  a normal page still succeeds, and the admitted wait finishes.

- **2026-12-07 — manager CSP and cross-origin mutation guard (#14c).** The embedded GUI now
  renders a fresh `script-src` nonce and a strict CSP plus `nosniff`/`DENY`/`no-referrer`/
  `Permissions-Policy` headers. Manager mutations require an `Origin` matching `Host` (or no
  browser fetch metadata for CLI/probe clients); cross-site requests get `403`. The last inline
  `onclick` was replaced with a delegated listener. Tests cover the nonce/CSP body, the absence of
  inline handlers, and same-origin/cross-origin/CLI mutations.

- **2026-12-07 — perp hardening and conditional product path.** The mark trigger worker now
  reads JSON-safe `triggerable`/`decision` views, so a BFF-generated 128-bit conditional id no
  longer makes the read handler panic and the live TP/SL pass runs every tick. Position reservations
  block concurrent reduce-only over-close, a fill-side guard rejects a flip, a mark checkpoint
  sweeps out-of-band risk-increasing resting orders (never reduce-only), and an O(1) active
  liquidation index makes the 10k mass-crash drill practical. The BFF exposes conditional
  placement/list/cancel and `account_risk`; the terminal adds a conditional ticket, TP/SL editor,
  conditional tab and wallet funding/insurance/OI/margin-ratio/ADL panels; the public mark stream
  carries `openInterest`/`insuranceBalance`/`fundingEpoch`.

- **2026-12-07 — live perp mark and host-proxy egress.** `perp-mark` now selects live venues
  with `--venues` (`binance`, `okx`, `bybit`, `gate`) and routes Binance/OKX/Bybit through
  `--proxy`; Gate.io uses a direct client so it remains a fallback. The OrbStack perp manifest runs
  `--live --venues binance,gate --proxy http://host.docker.internal:11003`, with a small host relay
  bridging QuickQ's loopback proxy. The mark moved from the constant 60k mock to live ~46–47k with
  sources `[binance, gate]`; funding, checkpoints and the BFF gate follow. The demo book was repriced
  to 47k (user 2 crossed the spread once), and the terminal chart now autoscales to include the mark
  line and trims mark/index to two decimals. The liquidator gained `--retry-ms` (default 60s) after
  the live mark exposed a leftover mass-drill position at 52k: without book liquidity its IOC
  retried every second and produced ~565 decisions. The worker now runs `arm64-v11` with a 60s
  retry (one submission, then skips); this was the motivation for the #46f backstop/auction slice.

- **2026-12-07 — mark/index fan-out over NATS and public price history.** `perp-mark` now publishes
  the latest `MarkView` on `<prefix>.mark.<instrument>` (`--nats-url` + `--nats-subject-prefix`) on
  every tick; the HTTP `/v1/mark/{instrument}` API remains the synchronous fallback for the BFF,
  funding and liquidation workers. `market_data_system` subscribes with `--mark-nats` (HTTP `--mark-url` after three quiet poll intervals, then a `healthy=false` stale frame when neither
  transport is available), keeps the Binance `markPriceUpdate` `p`/`i` shape and the
  subscribe-time snapshot, and projects `/fapi/v1/premiumIndex`,
  `/fapi/v1/indexPriceKlines` (Binance `pair` parameter) and `/fapi/v1/markPriceKlines` (Binance `symbol`
  parameter). With `--history`, healthy ticks are
  written to the additive TDengine `price_ticks` super table (`mark`, `idx`, tag `symbol`) and
  aggregated at read time. The CRD `MarketDataMarkSource` gains `natsSubject`; a NATS-only source
  renders `--mark-nats` and no HTTP fallback. Tests cover the payload shape, REST projection,
  renderer args/policy, and exact 18-decimal OHLC from TDengine (skipped unless `TDENGINE_URL`).
  Live OrbStack check (2026-12-07): the shared terminal's `/md/ws` emitted `markPriceUpdate`
  `p=47306.6`, `i=47329.65`, `P=47329.65`; `/md/fapi/v1/premiumIndex` returned the same mark/index;
  `/fapi/v1/indexPriceKlines?pair=BTCUSDT` and `/fapi/v1/markPriceKlines` served bars from
  `price_ticks`, which recorded about one healthy tick per second.

- **2026-12-07 — perpetual order-flow simulator.** Added `scripts/perp-sim.py`, a host-side
  BFF client that reads the live mark from `/md/ready` (or `/v1/mark/1`), keeps a two-sided maker
  ladder around it and sends market orders from a taker user. Prices are quantized to 0.01 and stay
  inside the 5% band; the taker opens to `--max-position` then closes in `--size` steps, so the
  terminal shows a moving book with depth, a trade tape and maker/taker positions. It tops up perp
  collateral from spot via the BFF wallet transfer and cancels stale maker orders at startup. The
  first live run used two quotes; the depth run uses eight levels per side (16 resting orders) and
  refills only the filled top level.

- **2026-12-07 — full-close margin dust.** A live ledger rollout exposed an exact invariant failure on
  restart: a full close set the position margin to zero but released the proportional
  `margin * close_qty / old_abs`, whose intermediate truncation can be one or more raw units smaller
  than the claim. The remainder stayed in the user's `held` bucket with no hold or position margin to
  claim it. `apply_fill_to_order` now releases the whole `margin_after_funding` when `new_size` is
  zero, and `full_close_releases_the_entire_position_margin` reproduces the 18-decimal case. The lab
  snapshot was repaired offline (the dust was added back to the open position margins) before the
  fixed image rolled. This changes the state produced by a full-close entry, so it is not a
  mixed-version-safe roll: upgrade every perp-ledger voter together (or stop the group first).

- **2026-12-06 — #46c index/mark service and pre-trade gate.** Added
  `perp_ledger/src/mark.rs` (three-reference mark, source quorum/outlier/staleness/deviation guards,
  exact exchange parsers, deterministic trigger pass) and `perp-mark` (live Binance/OKX/Bybit or
  file/mock source, `/v1/mark/{instrument}`, coarse checkpoint, live `TriggerPerpConditional`
  worker). The BFF now reads `perpMarkAddr` and rejects risk-increasing perp placements on an
  unhealthy/stale mark or an out-of-band limit price before the ledger or engine write; reduce-only
  orders skip the gate. The mark stays off-ledger and normal placements/fills write no mark. The
  control-plane `OrderSystemTarget` carries the new field, the OrbStack perp manifest adds the
  `perp-btcusdt-mark` Deployment/Service, and `docs/perp/MARK_PRICE.md` records the formula, worked
  example and evidence.

- **2026-12-06 — #46f funding + liquidation/insurance/ADL MVP.** Added `perp-funding` (venue-rate
  funding with `8/N` normalization and a bounded resumable sweep) and `perp-liquidator` (mark-price
  partial-first proposals with deterministic decision ids). The ledger now accepts `StartLiquidation`
  (validated mark epoch/position sequence/health/volume, bankruptcy price, reduce-only IOC order and
  outbox in one apply) and `FundInsurance`; a liquidation fill settles at current equity (the
  decision-time bankruptcy adjusted for funding/margin changes before the fill) and runs the
  grouped insurance → ADL (profitable margin clawback ranked by leveraged PnL) → pro-rata socialized
  loss waterfall. Funding sweeps cover a margin-capped payer shortfall from the same waterfall at
  End. The demo starts both workers and the smoke settles a funding epoch; the risk pipeline test
  covers open → funding → mark drop → liquidation → ADL through the real dispatcher/ingestor. Wire is
  v7, snapshot is v7 (v6 snapshots load and prune terminal history). Evidence: funding/liquidation
  math tests, state tests (idempotency/conflicts, stale mark/sequence, bankruptcy surplus/deficit,
  insurance depletion → ADL, funding shortfall), the live pipeline waterfall test, `MVP_SMOKE=1`
  (limit+market+funding+reduce-only close) and the OrbStack drill (funding epochs 1–5; mark
  60000→54000; users 101/107 liquidated at a 52000 bid; user 102 ADL; insurance balanced; BFF
  price-band rejection at 60000 and acceptance at 54000).

- **2026-12-05 — perp dispatcher/ingestor vertical slice.** `perp-dispatcher` is now the sole
  engine writer for perp intents; `perp-ingestor` consumes the engine event log and applies ordered
  fills to the perp ledger. The BFF defaults perp targets to durable pending intents, and a new
  pipeline test proves place→dispatch→engine→ingest→long/short positions. The inline perp write
  remains only as the `orderEntry: "inline"` migration fallback. Next: position/margin core.
- **2026-12-05 — perpetual is the top build priority.** The ranked queue now starts with the
  perpetual critical path: #46e dispatcher/ingestor, #46d position/margin core, #46b spot
  escrow/bridge, #46c index/mark, #46f funding/liquidation, #46g perp product/control plane. The
  spot/ledger platform queue follows. Foundation and BFF dual-ledger work are landed; #46f stays
  gated by D4/D6/D8.
- **2026-12-06 — PerpLedgerService control plane + OrbStack integration.** Added the
  `PerpLedgerService` CRD/model/renderer/operator path: it references a dedicated perp
  `TradingSymbol`/`SymbolShard` and a spot `LedgerService`, renders the perp-ledger
  StatefulSet/Services/PDB/NetworkPolicy, an instrument bootstrap ConfigMap and
  dispatcher/ingestor/bridge Deployments, and rolls stale voters one at a time. The perp-ledger
  binary applies `--bootstrap-instruments` on the elected leader; the engine NetworkPolicy admits
  `match-perp-ledger` workers on gRPC, and the spot ledger policy admits the perp bridge. The
  manager exposes `/api/v1/perp-ledger-services` (+ detail/manifests/upgrade/images) and a
  **perpetual** GUI view. `k8s_control_plane/deploy/perp-btcusdt.yaml` deploys the full market
  (engine shard, NATS market data, perp ledger, BFF, terminal) in OrbStack; the live smoke
  (`USER_A=103 USER_B=104 SEED=1 scripts/perp-mvp-k8s-smoke.sh http://127.0.0.1:24310`) passed
  limit + market + reduce-only close + deposit/withdraw. The market-data NATS source now ignores
  the engine's pre-configuration symbol-0 reset, matching the JSONL feed.
- **2026-12-06 — perpetual trading terminal.** The React terminal now selects a
  `product: "perpetual"` target as a real perp UI: `PERP`/isolated header, 1–20x
  leverage, base-volume limit/market orders, reduce-only, a collateral wallet
  with deposit/withdraw and transfer states, a positions tab (size/entry/
  mark/margin/liq/uPnL), and pending-intent polling through
  `/demo/api/orders/{id}`. `vite.config.ts` accepts local upstream overrides; the
  MVP script starts a market-data WebSocket service so the terminal can run
  against the local stack. A pre-configuration symbol-0 reset snapshot is now
  ignored by the market-data feed instead of quarantining the symbol.
- **2026-12-06 — V1 order placing path.** Completed the demo order path: perp
  market orders now carry a reference price for the hold while the engine order
  has no price; the ticket has a Reduce-only toggle that closes/reduces without
  reserving new initial margin and refuses a flip; quote-volume perp tickets are
  rejected with a clear error (base volume only); stop/iceberg shapes are
  rejected before the dispatcher. The MVP smoke now covers limit buy/sell,
  market fill and a reduce-only flat close end to end.
- **2026-12-06 — perpetual V1 MVP.** Added `scripts/demo-perp-mvp.sh` and
  `docs/perp/PERPETUAL_MVP.md`: one command starts the spot ledger, perp ledger, BTC/USDT
  engine, perp dispatcher, ingestor, bridge worker and demo BFF. `MVP_SMOKE=1` drives
  the real APIs through spot funding → bridge deposit → resting/crossing perp orders →
  positions → bridge withdrawal. The BFF now exposes `/demo/api/wallet/transfer`,
  `/demo/api/wallet/transfers` and `/demo/api/perp/positions`; the order desk has a
  collateral wallet and perp positions panel. Added `perp-cli` for idempotent demo
  instrument configuration and account/position reads. Also fixed bridge transfer JSON
  reads to carry the u128 transfer id as a string (browser-safe).
- **2026-12-06 — spot escrow + collateral bridge worker (#46b).** Added a replicated
  `BridgeTransfer` table to the perp ledger (snapshot/wire v6): direction, staged progress,
  failure reason, timestamps and a pending index. `perp-bridge` runs the worker and an admin CLI
  (`deposit`/`withdraw`/`status`/`list`/`reconcile`); the spot side uses the existing
  `Withdraw`/`Deposit` commands against a reserved escrow user, with bridge external refs
  namespaced under the high bit so the spot ledger image/version is untouched. Every leg is
  idempotent (`DuplicateExternalRef` and repeated perp credit/debit are success), so a crash
  between the two spot commands or before the perp credit resumes without double-moving funds.
  Reconciliation records `spot_escrow`/`liability`/`backed`, logs stuck/failed transfers, and
  gates new non-reduce-only placements/amends/conditional triggers with `bridge_not_backed`
  until the escrow covers perp user collateral. `perp_bridge.rs` covers a full deposit/withdraw
  round trip, crash recovery after each spot leg, duplicate completion, a failed over-sized
  withdrawal and the under-backed risk gate.
- **2026-12-06 — perp TP/SL decisions and D21 router (#46e).** Added mark-triggered
  `PlacePerpConditional`/`CancelPerpConditional` with a per-instrument ordered trigger index,
  bounded `TriggerPerpConditional` decisions carrying `mark_epoch`/`mark`/`position_seq`, stale
  mark/position/not-crossed rejection, idempotent `decision_id` and a decision-driven outbox
  submit. Added target close-only gates, an append-only sequence→cell binding log and
  `ApplyPerpPostings` with a page-aligned cursor. `PerpRouter` consumes an engine stream once,
  keeps same-cell fills atomic and splits cross-cell fills into one idempotent posting per cell;
  its CLI is `perp-ingestor --cell id=ledger_addr`. Snapshot/wire bumped to v5. Tests cover
  place/trigger/cancel, duplicate decisions, stale inputs, snapshot round-trip, a dispatcher TP/SL
  e2e, a two-cell split with duplicate-posting skip, amend routing through the re-priced binding,
  expired-cursor close-only and unbound close-only. The live mark-trigger worker waits for #46c.
- **2026-12-06 — perp amend (#46e).** Added `AmendPerpIntent`/`ConfirmAmend`/`RejectAmend`, pending
  amend state, hold delta reserve/release, snapshot/wire v4 and the BFF ledger-only amend route.
  The dispatcher writes the engine amend and binds a re-priced sequence but deliberately leaves
  confirmation to the ingestor's replicated `Amended` event; that preserves old terms for a fill
  ordered before the event. Tests cover reserve/confirm/reject, event confirmation/sequence rebind,
  a dispatcher→engine→ingestor amend pipeline and the BFF pending amend. The next #46e remainder is
  TP/SL decisions and the D21 router.
- **2026-12-06 — perp dispatcher/ingestor hardening (#46e).** Added replicated perp outbox leases
  (`ClaimOutbox`, snapshot/wire v3, lease owner/expiry/attempts, target-filtered claim pages,
  renewal and expiry tests). The dispatcher now claims a page, groups records by engine target,
  coalesces each target group into one engine `Batch` (≤128 requests) and commits the resulting
  binds/rejects/cancels in one ledger `Batch`; duplicate replicas are safe. Rejected cancels now
  keep the resting order open and retire the cancel record. Added `PerpIngestorSet` and repeated
  `--ingest target=addr=engine_id=instrument` mappings so one process can poll many targets.
  Evidence: a two-target/two-engine pipeline runs through one dispatcher and one ingestor set
  (one engine batch per target), and `target_scale.rs` claims/binds 1,000 targets with 1,000
  per-target cursors in ~1 ms (debug). Next #46e remainder: perp amend, TP/SL decisions, D21 router.
- **2026-12-06 — amend confirm/ingest ordering (#45g).** `ConfirmAmend` is idempotent, so the
  dispatcher and the ingestor can both confirm one amend (or a delayed dispatcher retry can
  confirm after the event). The ingestor only confirms a `pending_amend` whose terms match the
  `Amended` event; if the dispatcher/BFF already confirmed that amend or a later one, the event is
  treated as already applied and only an engine identity change is bound. A rapid same-sequence
  amend burst therefore advances the cursor without `amend_mismatch` or a close-only gate. Unit
  tests cover two rapid same-sequence reductions, a newer confirmed reprice with a delayed bind,
  duplicate confirm, target status and cursor advancement. The replay driver's 0.6 s amend pause is
  no longer required for correctness (it remains harmless).
- **2026-12-06 — perp position/margin core (#46d).** The perp ledger moved to wire/snapshot v2
  and landed the isolated-margin lifecycle (hold→position margin, proportional release on partial
  close, flip/margin reset), entry/realized/unrealized PnL, liquidation price from the maintenance
  tier, separate long/short per-instrument liquidation indexes with nearest-first candidates,
  incremental OI/position counts, grouped insurance-pool registration and price-weighted funding
  sweeps (`BeginFundingSweep`/`SettleFundingChunk`/`EndFundingSweep`, deterministic user cursor,
  `chunk_id` idempotence, stale-epoch rejection, delta-only accrual). The BFF read surface adds
  risk, instrument risk, liquidation candidates, funding, funding-sweep and insurance keys. The
  new `cargo bench --bench positions` measured 1M positions: 301 ms index restore, 0.75 µs fill
  apply p50 / 1.13 µs p99, 5.18 ms per 10k-position funding chunk, 128 B/position. Next is #46e
  hardening; #46f owns liquidation execution, the funding schedule/premium producer and ADL.
- **2026-12-05 — order BFF serves spot and perp ledgers.** The BFF target schema gained
  `perpLedgerAddr`/`perpInstrument`/`perpTarget`; a perpetual target reserves perp margin via
  `PlacePerpIntent`, binds/rejects the engine sequence, and exposes the perp account, positions,
  mark and USDT collateral in the existing state/assets APIs. The spot path is unchanged. An e2e
  test runs a real perp ledger and engine through the BFF. The perp dispatcher/ingestor, TP/SL
  decisions, wallet transfer and control-plane renderer landed in later entries.
- **2026-12-05 — perp ledger foundation.** `perp_ledger/` now boots a separate OpenRaft
  `matchengine-perp-ledger` with wire/snapshot v1 (superseded by v2 on 2026-12-06), instruments,
  USDT collateral accounts/holds,
  idempotent bridge credit/debit, perp intents/outbox, ordered engine-event apply, mark
  checkpoints, gRPC write/read, snapshots/restart and CI coverage. Funding, liquidation/ADL and the control-plane CRD
  remain; the dispatcher/ingestor and bridge landed in later entries.
- **2026-12-05 — perpetual competitive review.** Binance, OKX, Bybit, Hyperliquid, dYdX and
  Deribit practices are recorded in [`docs/perp/PERPETUAL_INDUSTRY_NOTES.md`](./docs/perp/PERPETUAL_INDUSTRY_NOTES.md):
  three-reference mark with price bands, `8/N` funding intervals, incremental liquidation with a
  bankruptcy/insurance/ADL waterfall, grouped insurance pools, notional risk tiers, and the
  portfolio-margin gap (D19). The transferable parts are folded into `PERPETUAL_DESIGN.md`.
- **2026-12-05 — D1 decided: separate perp ledger + bridge.** For a perp-first product with
  independent releases, the perp Raft group owns perp collateral, positions, orders/outbox,
  funding and insurance; the spot ledger is untouched and a reconciled bridge moves USDT. The
  unified ledger is the fallback only if D19 requires a unified spot+perp margin account. D11 is
  also decided: the perp ledger scales by user-ID range, aligned with the spot/order-system shards;
  the engine stays per symbol. Design: [`docs/perp/PERPETUAL_DESIGN.md`](./docs/perp/PERPETUAL_DESIGN.md).
- **2026-12-05 — component version bump to `0.0.16`.** The engine, fuzz crate, market-data
  system, ledger, order system, control plane and trading terminal (Rust and npm) are all
  `0.0.16`; every `Cargo.lock` and `package-lock.json` was refreshed to match.
- **2026-12-04 — ledger submit coalescing and placement throughput (#41b).**
  The ledger API `Submit` handler now enqueues into a bounded 4,096-slot `mpsc`; one writer task
  drains up to 128 already-queued commands into a single `client_write(LedgerCommand::Batch)`, so
  one WAL append/fsync covers every write that arrived behind the in-flight one. Apply recurses
  through `LedgerState::apply`, so each sub-command keeps its own sequence and response and the
  gRPC server returns the sub-response. Wire envelope 6 appends `Batch` (snapshot 6 unchanged);
  only a new leader writes a `Batch`, so a followers-first roll is safe. `/metrics` exposes
  `ledger_submit_batches`/`ledger_submit_commands`; `tests/submit_batch.rs` proves 64 concurrent
  placements coalesce into <16 entries with per-caller sequence/response, and
  `state::tests::batch_applies_each_command_with_its_own_sequence` covers apply. Live gRPC
  `PlaceIntent` on the lab leader with every-append fsync: 61.6 / 1,889 / 5,047 / 8,010 intents/s
  at C=1/8/32/64 (C=64 +15% over one write per entry) and 16,258/s at C=256. In-cluster BFF
  placement (fortio, direct Service, IOC): 220/844/2,795/4,244/6,752 orders/s at C=1/8/32/64/128,
  8,907/s with two BFF replicas. The earlier 465 orders/s baseline was bounded by the starved
  single ingress controller (100m CPU request, ~800 rps on a trivial endpoint) plus the
  per-append fsync. Rolled ledger `arm64-v38`; design and measurements in
  `docs/QUEUE_OF_QUEUES.md` and `docs/ORDER_SYSTEM_BENCH.md`.

- **2026-12-04 — outbox quarantine gate, ledger readiness and cell reset.**
  A 128-concurrency placement burst exposed three faults. (1) The dispatcher quarantined any
  Pending record 100k ledger sequences behind the head, which destroyed ~325k healthy queued
  intents that no dispatcher had ever written; quarantine now requires a prior replicated claim
  (`ClaimOutbox` increments `OutboxRecord.attempts`, returned as the pre-claim count) and a
  never-claimed stale record is dispatched normally. (2) `/ready` required
  `applied >= last_log`, so a voter flapped unready whenever a write was in flight and the API
  Service and operator roll gate flapped with it; readiness is now a known leader plus an applied
  state machine (reads keep the `min_seq` barrier). (3) `Raft::new` replays the retained WAL
  before the status listener binds, and the 1 s liveness probe killed a voter mid-replay; voters
  now carry a 10-minute `/health` startup probe. The renderer/API also reject a whitespace-joined
  image reference, after a `LedgerService.spec.image` corrupted into three newline-joined
  digests produced `InvalidImageName` voters. The 445k-order / 325k-quarantined state made every
  `ApplyEngineEvents` page clone ~1 GB and pinned the apply lock, so the disposable cell was reset
  (StatefulSet + PVCs under a paused operator), reseeded (users 0-2 six assets, 9001 EUR/USD) and
  the BFF restarted to clear its pre-wipe `last_seq` read barrier. Rolled ledger `arm64-v39`,
  operator `v125`/`v126`; place → dispatch → cancel smoke test passes, 3/3 ready, 0 pending, 0
  quarantined. Follow-ups: #41a (copy-on-write batch apply), #41e (prune terminal/quarantined
  records), #41b (dispatcher batching). The dispatcher batching slice then rolled ledger
  `arm64-v40` and operator `v127` with `dispatcherBatchMax: 128`; the live drain measurements are
  in [`docs/ORDER_SYSTEM_BENCH.md`](./docs/ORDER_SYSTEM_BENCH.md).

- **2026-12-04 — per-target ingestor Lease and HPA (#39a).**
  Added a Kubernetes `coordination.k8s.io/v1` Lease guard to the ingestor: each target's Deployment
  acquires `<cell>-ingestor-<target>` before reading pages, renews it every 5 s with a 15 s TTL,
  and a losing worker pauses instead of duplicating cursor work. The operator renders a per-cell
  ServiceAccount/Role/RoleBinding (`leases` get/create/update/patch), mounts the token only on
  ingestors, and renders one HPA per target Deployment (`minReplicas: 1`, `maxReplicas` from
  `ingestorMaxReplicas`, default 3; CPU `ingestorCpuPercent`, default 70). Ingestor Deployments omit
  `spec.replicas` so the HPA owns the scale. Rolled operator/manager `operator-v123` and ledger
  `arm64-v33`; all six targets show a Lease and HPA. Manual gbpusd scale to 2 left one holder and
  one paused standby; deleting the holder moved the Lease to the standby. Ledger and
  k8s-control-plane suites, clippy and fmt pass.

- **2026-12-04 — fleet archive coverage (#45f).**
  Deployed `k8s_control_plane/deploy/event-archives.yaml`: six per-target PVC/Deployment pairs and
  the additive engine NetworkPolicy, image `matchengine-events-bridge:arm64-v2`. All six archives
  report `lag_events 0` / `retention_gap 0` on `/metrics` and `/ready` 200. Prometheus now discovers
  six `match-events-archive` targets (all `up`) and loads the four archive alerts
  (`Down`, `RetentionGap`, `CursorLag`, `LineGrowthStalled`). A `gbpusd` pod restart resumed from
  the saved cursor (`6,892,891 -> 6,893,193`, 136 events, no gap); a live GBPUSD market buy was
  observed in the archive. The old `event-archive-eurusd` v1 Deployment was upgraded in place on
  the retained PVC.

- **2026-12-04 — borrowed exchange-style REST subset.**
  The order BFF now serves an unsigned, local Binance-style `/api/v3/*` subset (`order`,
  `openOrders`, `account`, `exchangeInfo`, `time`). It is a parameter/response adapter over the
  ledger-only path, not a Binance client: no outbound Binance calls, credentials or SDK. Query and
  cancel accept `orderId` or `origClientOrderId`; placement accepts the usual `newClientOrderId`,
  `quantity`/`quoteOrderQty`, stop/iceberg fields and `newOrderRespType=FULL`. Signed auth is
  tracked as #37g. The end-to-end test exercises place/query/cancel through this surface.

- **2026-12-04 — ledger-only order entry (#37f).**
  The order BFF now defaults to ledger-only mutation for targets with `ledgerAddr`: `place`,
  `cancel`, `amend` and batch reserve through the ledger, wait for the replicated bind/terminal
  state, and never submit the engine themselves. `--order-entry inline` (env
  `ORDER_ENTRY_MODE=inline`, or per-target `"orderEntry":"inline"`) is the migration fallback.
  The dispatcher now defaults to `--grace-ms 0` / `--poll-ms 25` and checks the local pending page
  before appending a replicated `ClaimOutbox`, so ledger-only entry is prompt without an idle Raft
  write stream. Added `order_system/src/ledger_order_entry_test.rs`, an end-to-end test with a real
  ledger, dispatcher and engine: one placement produces exactly one engine order, a duplicate
  client key returns the bound sequence without a second write, a same-price amend stays on the
  resting sequence, and a cancel is dispatched by the worker. It also covers the borrowed
  `/api/v3/*` place/query/cancel path. `order_system` 70 tests, ledger suite, clippy and fmt pass.
  Rolled `matchengine-ledger:arm64-v32` (voters 3/3, dispatcher `grace=0 poll=25ms`) and
  `matchengine-order-system:arm64-v33` (all six startup targets report `[ledger]`). Live GBPUSD:
  a borrowed `POST /api/v3/order` filled at 1.122, a resting 1.00 buy appeared in `openOrders`, and
  `DELETE /api/v3/order?origClientOrderId=live-2` removed it.

- **2026-12-04 — engine-write ownership decision (#37e).**
  Added `docs/ENGINE_WRITE_OWNERSHIP.md`: the order BFF will call only the ledger for mutations
  (`PlaceIntent`/`CancelIntent`/`AmendIntent`), the ledger outbox/dispatcher is the sole engine
  writer, and the BFF waits for the bound/terminal state or returns `202` with the intent location.
  The document records the handoff sequence, failure rules, rejected alternatives and the #37f
  implementation/acceptance plan. The existing inline BFF mutation path is migration-only; no BFF
  behavior changed in this decision step.

- **2026-12-04 — crash/eviction recovery matrix (#45e).**
  Added `docs/spot/LEDGER_RECOVERY_MATRIX.md` mapping each required case to its test and invariants.
  Extended `single_node` with a close-only/quarantine/lease restart test: after a snapshot and
  reopen, the gate, quarantined outbox, `Unknown` intent, hold, pending intent and replicated lease
  survive; another worker cannot claim the live lease and the owner can renew it. Strengthened
  `resync_e2e` with a second archive replay that leaves the cursor and state hash unchanged, and
  made the dispatcher recovery test explicitly simulate a crash after the engine write but before
  the bind (retained `intent:60` lookup, original sequence bound, no second engine order). The
  existing quarantine test now documents the engine-submission-eviction lookup-miss path. Ledger
  suite 48 lib + 7 single-node + dispatch/resync/ingest tests, clippy and fmt pass. No runtime
  rollout was needed.

- **2026-12-04 — durable/replicated outbox claim lease (#37a).**
  `ClaimOutbox` is now a Raft `LedgerCommand` instead of a leader-local mutation. The claim returns
  `LedgerOutcome::OutboxClaimed` plus the claimed records; outbox leases are part of
  `CanonicalState` and persist in snapshot v6, so a leader change or restart cannot hand the same
  record to another dispatcher before expiry. The internal wire envelope is now 5; v5 and v4
  snapshots still decode (with empty leases). Added a v6 snapshot lease round-trip test, a v5
  compatibility test, and a leader-transfer test proving another worker cannot reclaim a live lease
  while the owner can renew. Also recorded the engine-write ownership follow-ups (#37e/#37f) from the
  BFF-versus-outbox discussion. Ledger suite 48 lib tests plus integration tests, clippy and fmt
  pass. Built and rolled ledger `arm64-v31` and order-system `arm64-v31`: order entry was paused,
  ledger workers were drained, all three voters rolled to wire 5/snapshot 6, the BFF rolled, and
  workers were re-enabled; one full replay pass then completed with `http_errors=0` and no closed
  targets.

- **2026-12-04 — replay `target_closed` fix and ledger `arm64-v30` roll.**
  The continuous replay was failing because target 13 was close-only after an `UnknownSequence`
  ingest and because the BFF's engine-write/ledger-bind race could close an otherwise healthy
  target. `IngestConfig` now gives `UnknownSequence` a 5 s bind grace (CLI
  `--unknown-sequence-grace-ms`) before writing the close-only gate; a regression test proves the
  first rejection keeps the target open and an expired grace closes it. Built and rolled ledger
  `arm64-v30` across all three voters, six ingestors and the dispatcher. The replay driver now
  tracks each order id's real engine sequence from the BFF `Amended` event (not the amend request
  sequence) and pauses 0.6 s after amends so the ingestor does not lag a rapid amend burst. Three
  consecutive `replay-continuous.sh` passes completed with `http_errors=0` and target 13 stayed
  open. Targets 12 and 13 were repaired from their stale cursors and reopened; the residual
  confirm/ingest ordering gap for rapid amends is tracked as #45g.

- **2026-12-04 — roadmap cleanup and lab-first re-rank.**
  Removed the completed `#19`/`#19a` rows from the unsplit backlog and the completed `#45a`/`#45b`
  pieces from the active breakdown; their detail remains in History and git. Re-ranked the top 10 to
  contain only fully lab-verifiable (`Lab=yes`) pieces: `#37a`, `#45e`, `#45f`, `#39a`, `#11`,
  `#7a`, `#14a`, `#20a`, `#13a` and `#18a`. Demoted `#1a`–`#1e`, `#45c`, `#43a`, `#45d`, `#38a`
  and `#40a` to the production-gate tier with their P0/P1 severity unchanged; `#2`, `#8` and the
  blocked `#9`/`#10` are also gates. Next lab pieces: `#7b`, `#7c`, `#14c`, `#20b`,
  `#13b`, `#37b`, `#39b`, `#39d` and `#43b`.

- **2026-12-04 — OrbStack rollout of the trade-tape replay.**
  Built and loaded `matchengine-marketdata:history-arm64-v25` and
  `matchengine-trading-terminal:arm64-v12` (tarballs under `dist/images/`). Rolled all five
  `MarketDataService` CRs one at a time (`global-marketdata` first, then the four fast services) and
  the legacy terminal Deployment; every pod reports the new image and all five CRs are `Ready`.
  Verified end-to-end through the terminal proxy: `eurusd@trade` replayed 50 cached prints in
  ascending order with `snapshot:true`, a subsequent generated fill arrived as a live frame without
  the flag, and the temporary test orders left the book empty. `docs/RUNBOOK.md`,
  `trading_terminal/README.md` and `market_data_system/README.md` now reference the rolled tags.

- **2026-12-04 — terminal trade-tape replay on subscribe.**
  The market-data feed now keeps the last 50 fills per symbol in `SharedState`. A terminal-profile
  `<symbol>@trade` subscription replays them oldest first before live prints, using the normal
  public Binance trade shape plus `snapshot:true`; the fast single-symbol profile stays live-only,
  matching Binance's `@trade` stream. Binance exposes the equivalent recent-trades list through
  `trades.recent`/`GET /api/v3/trades` (oldest first, default 500, max 1000); the replay keeps that
  record shape and order with a fixed 50-print limit. The trading terminal and the test page now
  key each print by the stable Binance id `t`, so a replay/live overlap at the subscription
  boundary is shown once; the terminal also skips replayed prints when folding trades into its
  chart bars, because the chart is already seeded from history and live klines. New WS tests cover
  the 50-trade replay order, the live print after it, and the fast live-only path. Market-data
  104 lib + 33 history + 33 WS tests, clippy and fmt pass.

- **2026-12-04 — #19 review fixes and residual follow-ups.**
  The review in `docs/CODE_REVIEW.md` Part III found two important regressions in the #19 work and
  fixed them: pipelined `/klines`/`/bars` could exceed the `--max-history-queries` query
  admission bound (now every read-query future holds a `history_query_slots` permit), and
  default-range `last_ts` reused the 500 ms source cache, which could hide the newest bar while
  `X-Bar-Sealed-Through` was already fresh (now a fresh point lookup). It also fixed the unused
  global source probe on explicit ranges and the 500 ms empty-miss cache; the reuse test was split
  so cache reuse is deterministic. The #19a follow-up then closed the accepted low findings: held
  latest-value bytes reserve against `QueueBudget` and release on replacement, removal or abort;
  unsubscribe drops the receiver and held value before its control ack; cold retention probes are
  single-flight; the page/previous-close pair uses `try_join!`; and the deferred-vs-dropped metric
  meaning is documented in code and the README. The 60 s KEEP cache remains an accepted migration
  trade-off. New regressions cover held-value accounting, unsubscribe-with-pending,
  superseded-value release, cold-retention single-flight, and the final-value tests now avoid the
  1 s read gap. Market-data 104 lib + 33 history + 33 WS tests, clippy and fmt pass.

- **2026-12-03 — WebSocket final-value flush and history read-path coalescing (#19).**
  The terminal forwarder now holds one pending latest-value frame per subscription and flushes the
  newest payload at the conflation deadline or the next per-connection frame-budget refill instead
  of dropping it; a monotonic pending sequence prevents budget starvation across streams. Raw
  frames are written as `bytestring::ByteString` over the shared `Bytes` (no write copy), and
  subscribe-time depth/BBO/kline inputs are cloned under `SharedState` and JSON-encoded after the
  lock is released. `/klines` pipelines independent TDengine probes and reuses a short-lived
  `HistoryCatalog` snapshot (newest bar per interval, 500 ms, for source selection; empty miss,
  50 ms; verified retention, 60 s) with per-key single-flight for source probes; default-range
  `last_ts` remains a fresh point lookup so a newly written bar is not hidden. The range source
  probe lost its redundant `has_bars` call, and every read-query future takes a
  `--max-history-queries` slot so pipelining does not widen the TDengine bound. Regression tests
  cover the quiet-window flush, the budget-refill flush, two streams sharing a one-frame budget,
  concurrent subscribe/diff boundary, catalog coalescing/reuse/empty-miss expiry, and default-range
  freshness after a warm source probe.

- **2026-12-03 — OrbStack engine `v11` roll.**
  Built `matchengine-raft:k8s-nats-arm64-v11` with `market-data-nats` and rolled `fx-eu-01`,
  `fx-sup-01` and `me-btcusdt` one pod at a time (`fx-eu-02` remains Reserved). All nine engine
  pods are Ready on v11; the six desks report healthy engine state, ledger `v29` cursors are
  preserved (`12:53,952`, `13:6,728,197`), outbox pending/quarantine/lag are zero, and the eurusd
  archive remains live. v11 carries live-order submission pinning/terminal event-window retention,
  the `submission:<client_order_id>` read key and the follower-linearizer membership retry.

- **2026-12-03 — Retention metrics/alerts and fatal-ingest close-only (#45b).**
  Added `ledger_targets_close_only` to the ledger metrics and Prometheus scrape annotations to the
  `LedgerService` renderer/static manifests. Added a pod-discovered `match-ledger` scrape job and
  `LedgerNoLeader`/`LedgerTargetCloseOnly`/`LedgerOutboxQuarantined`/`LedgerOutboxLag` alert rules.
  Rolled operator `operator-v122` (annotations) and ledger `arm64-v29`, restored Prometheus, and
  verified all three `match-ledger` targets up. Live drill: closing EUR/USD fired
  `LedgerTargetCloseOnly` and reopening resolved it. The drill also exposed a real target-13 stall
  on an unbound legacy `Amended` event: v29 now ignores unbound lifecycle events (fills still
  block), and any fatal page error closes the target. Target 13 caught up to engine tail
  `6,728,197:0`, was reopened, and the alert resolved; outbox pending/lag returned to zero.

- **2026-12-03 — Durable event archive and `ledger-cli resync` (#45a).**
  Added `ledger/src/archive.rs`, a JSONL reader for the `events_bridge` archive that skips the
  ledger cursor and duplicate lines and converts through the live-ingestor validation. Added
  `ledger-cli resync --archive ... --target ... --engine-id ... [--after] [--batch] [--dry-run]`,
  which submits `ApplyEngineEvents` pages and stops on the first rejection. Added
  `match_engine/docker/events_bridge.Dockerfile` and
  `k8s_control_plane/deploy/event-archives.yaml` (PVC, `Recreate` Deployment, additive engine
  NetworkPolicy) plus runbook/README instructions. Tests: archive cursor/dedup/batch reader and a
  real ledger API resync through the CLI binary, and a forced-gap e2e: a real engine with a
  three-event window evicts the first archived event after the ledger applied it, then
  `ledger-cli resync` advances the cursor through the JSONL archive. Lab: deployed
  `event-archive-eurusd` (2 Gi PVC, one Running replica) and it caught up to eurusd `53,952:0`
  (15.9 MB JSONL); ledger `v29` carries `resync` and a dry-run parsed the live archive without
  moving the cursor. Fleet archive copies/continuity are tracked as #45f.

- **2026-12-03 — Queue reorganized into top-10 round-sized pieces.**
  Large parents `#1/#7/#13/#14/#18/#20/#37/#38/#39/#40/#41/#43/#45` were split into
  `#<parent><letter>` pieces with explicit completion criteria. The ranked queue now shows only the
  current top 10 pieces; already-round-sized items sit in the unsplit backlog and the full piece
  breakdown follows. `#45a` (archive resync) and `#45b` (retention metrics/alerts) are done;
  `#45c` is next. Re-rank after each round and close a parent only when all its pieces close.

- **2026-12-03 — Dispatcher retention monitor (#45).**
  The dispatcher now compares each target's replicated ledger cursor with the engine's
  `EventsStatus.oldest_event_id` every `--retention-interval-ms` (default 5 s; 0 disables) and
  submits a replicated close-only gate when the cursor is older. It re-publishes after 30 s if an
  operator reopens the target before the cursor is repaired. This covers a stopped ingestor that
  cannot observe `CursorExpired`. A real-engine/ledger e2e forces cursor `0:0`, asserts the target
  becomes close-only, and keeps the existing place/cancel/recovery paths green. Ledger suite 44
  lib + integration tests, fmt/clippy clean.

- **2026-12-03 — Engine submission retention and dispatcher auto-recovery (#45).**
  The engine now pins `SubmissionRecord`s for orders still resting in the book or parked as stops;
  only dead records are evicted once the map exceeds `MAX_SUBMISSIONS` plus 1/8 slack. Added
  `/read submission:<client_order_id>` returning the retained record or `null`. Before quarantining
  a stale Submit, the dispatcher performs a linearizable engine lookup and binds the original
  sequence without a second engine write; lookup errors remain retryable, and only a definite miss
  quarantines. Terminal records are also retained while their entry is still in the event window,
  so the lookup remains valid exactly while the terminal event can still be replayed; after that
  they follow the normal bounded eviction path. Tests: live-vs-dead eviction, terminal
  event-window retention and the new read key; a real-engine dispatch e2e recovers a stale Submit
  with exactly one engine order; engine 241 lib + 120 integration and the full ledger suite pass.

- **2026-12-03 — Active queue compacted; completed portions moved to History.**
  The ranked table now lists only remaining work. Completed detail already lives in the existing
  entries: #2 historical-bar live validation (`history-arm64-v23`), #37 gRPC enforcement and lab
  integration, #39 transport/HA/CRD work, #41 benchmark/tuning, #42 follower reads and #45
  gate/quarantine. Also consolidated here: generic Prometheus metric emission (#15); local PVC,
  `docker save`/`load` and signed-CRD backup validation (#9); E08 forced fallback (#10); the 4,096
  done-outbox cap and 1,000-event ingestor page (#43); and the decision that the Aeron Raft
  transport is not adopted (#30; `docs/TRANSPORTS.md` is historical).

- **2026-12-03 — Ingestor/dispatcher retention boundaries (#45, first slice).**
  Added a replicated close-only target gate (`SetTargetStatus`/`TargetClosed`) that the ingestor
  writes when `CursorExpired` proves the engine event window moved past its cursor; new
  `PlaceIntent`/`AmendIntent` commands reject while cancels continue. Added stale-outbox
  quarantine (`QuarantineOutbox`, `OutboxState::Quarantined`, order state `Unknown`, hold retained)
  at `--quarantine-after-seqs` (default 100,000, below the engine's 262,144-entry dedupe window),
  plus `ledger_outbox_pending`/`_quarantined`/`_oldest_lag_seqs` metrics and console target rows and
  actions. Snapshot v5 uses an explicit v4 decoder (postcard has no field defaults); the wire
  envelope stays 4 with appended command/outcome variants. Operator paths: `ledger-cli
  close-target/open-target`, console `target-status`, and rebind/cancel-intent for quarantined
  orders. Tests: state close-only/quarantine cases, ingestor cursor-expiry gate, gRPC target-status
  command, and dispatcher quarantine e2e. Live OrbStack: workers off, voters rolled followers-first
  from `arm64-v26` to `arm64-v27`, workers and BFF `arm64-v30` restarted; all six targets ingest,
  cursors 12 `53,952:0` and 13 `6,727,858:0` preserved, user 9001 balances exact. A live EUR/USD
  close-only attempt returned `409 target_closed` with no hold; after `open-target`, a 0.9 USD hold
  placed and released on cancel. A forced v5 snapshot then a leader pod delete restored from it
  (term 11, seq 73,408, all three voters ready) with the same cursors and balances. Quarantine is
  fail-closed, not automatic exactly-once: a durable engine client-order lookup and event
  archive/resync remain open.

- **2026-12-03 — Dispatcher rejection parity (#44) fixed.**
  The inline BFF already treated an application `Rejected` event as a failure, but the outbox
  dispatcher only checked `response.error`, which is unset for FOK/post-only place rejections and
  `amend_would_cross`. `dispatch::submit` now rejects a place when the response assigns a sequence
  and carries a `Rejected` event for it, and `dispatch::amend` rejects any rejected amend event
  before `ConfirmAmend`/bind. Added a unit test for the event predicates and extended
  `ledger/tests/dispatch_e2e.rs` with a FOK place and a crossing amend against the real
  engine/ledger; both intents finish rejected/unchanged with holds released and the outbox clean.
  Built and rolled ledger `arm64-v26`; BFF `arm64-v29` is unchanged.

- **2026-12-03 — Order-system placement benchmark and tuning.**
  Benchmarked every ticket shape through the ledger-enforced BFF on EUR/USD:
  single-order placement peaked around 335-420 orders/s at concurrency 8, with
  two synchronous ledger Raft writes (`PlaceIntent` + `BindOrder`) plus one
  engine entry per order; amend was the slowest shape and the standalone
  dispatcher added a duplicate engine entry on ~0.3 orders/order. The run also
  exposed a terminal-event/bind race for no-fill market/IOC orders (the ingestor
  ignored a `cancelled` event for a not-yet-bound sequence and the hold stuck).
  Implemented: no-fill terminal intents use `BindAndFinish` to record the engine
  sequence and release the hold in one ledger entry, and a retry that reaches an
  existing non-`PendingSubmit` intent returns the stored ledger state without a
  second engine write. The dispatcher defers new outbox records for 2 s and
  re-checks the outbox state, the ledger has a `BindOrders` batch command and the BFF a 64-order
  `POST /demo/api/orders/batch`, completed outbox history is capped at 4,096,
  the ingestor page default is 1,000, and `--wal-sync`/`--workers` are available
  as explicit knobs. Rolled ledger `arm64-v24`/`arm64-v25` (voters then
  workers) and BFF `arm64-v28`/`arm64-v29`. Post-tuning single-order C=32 moved from 157 to 213 orders/s
  (+36%) and p99 from 783 to 556 ms while engine entries/order fell from 1.31 to
  1.03; batch entry reached 2,745 orders/s at 4 concurrent batches and 4,326
  orders/s at 8, with no bind errors and no stuck holds after 4,000 single IOC
  plus 1,152 batch orders. Report and harness: `docs/ORDER_SYSTEM_BENCH.md`,
  `scripts/bench_order_system.py`.

- **2026-12-03 — OpenRaft 0.10.2 rolled out to the OrbStack lab.**
  Stop-the-world, because mixed 0.10.0/0.10.2 peers are unsupported: paused
  `OrderSystem/orders`, shut down all six symbols, paused `LedgerService/ledger-ha`
  (voters and workers to zero), scaled the operator to zero and patched the images
  while no engine was running. Engine shards moved to
  `matchengine-raft:k8s-nats-arm64-v10`, the ledger voters/ingestor/dispatcher to
  `matchengine-ledger:arm64-v21` and the BFF to
  `matchengine-order-system:arm64-v24`; `fx-eu-02` remains `Reserved` and only had
  its image metadata patched. The supervisor shard (`fx-sup-01`) keeps its pods
  after its last child symbol stops, so it was scaled to zero explicitly before the
  swap. Restored the operator, unpaused the ledger (`3/3` voters, leader elected),
  started all six symbols and unpaused the order system. Every shard is `Ready`, the
  ledger is `Ready 3/3` and the BFF is `Ready 1/1`; the books reopened at the
  pre-upgrade sequences (eurusd 23715, gbpusd 2860287, eurgbp 211, nzdusd 6, eurchf
  9, btcusdt 8832). A eurusd place/cancel smoke test settled end to end (rested
  23715, cancelled 23716, intent `cancelled` with the hold released). The
  pre-existing target-13 stall at `InsufficientHold` (event 6350755:1) was
  repaired later the same day; see the target-13 entry above.

- **2026-12-03 — Target-13 ledger stall repaired.**
  Two defects combined. A market buy reserved only at the last-trade protection
  price, so fills at 1.1/1.111 exceeded the hold; the ledger now funds a fill-time
  shortfall from the owner's available balance and rejects only when that balance
  is also short. Separately, the BFF and the outbox dispatcher bound an amended
  order to the amend request's own sequence instead of the identity in the
  engine's `Amended` event, so four buy-5-at-1.1 makers (2859947, 2860045,
  2860143, 2860241) had no ledger sequence for their fills. Fixed both binders
  to follow the `Amended` event (a same-price reduction keeps the resting
  sequence; a price move binds the new one) and rebound the four existing
  intents through the console action. Rolled the ledger from `arm64-v21` to
  `arm64-v22` (shortfall top-up) then `arm64-v23` (dispatcher amend identity)
  and the BFF to `arm64-v26`; target 13 caught up from `6350755:0` to the tail,
  all four makers and the original taker settled, and a depth-priced market-buy
  sweep plus a same-price amend/cancel test settled with the cursor current.
  The events after the catch-up were deduped cancel retries, not skipped fills.

- **2026-12-03 — OpenRaft 0.10.2 migration.**
  Upgraded the engine, ledger, order system, market-data service and fuzz crate from `0.10.0` to
  `0.10.2`, pinning `openraft`, `openraft-rt`, `openraft-rt-tokio` and the new `openraft-legacy`
  dependency exactly. The unary gRPC append mirror now uses the serde
  `openraft_legacy::network_v1::AppendEntriesResponse`; follower reads carry the separate no-op and
  committed log IDs required by the 0.10.2 linearizer. Updated the snapshot-cursor test to accept a
  follower that installs the snapshot and immediately applies the post-snapshot tail. Engine 359,
  ledger 55, order-system 58, market-data 162 and control-plane 270 tests pass, plus the 1.89 MSRV
  checks and the nightly fuzz check. A 0.10.0 release binary's snapshot + WAL re-opened under 0.10.2
  and served the recovered book. This is a coordinated cluster upgrade; mixed 0.10.0/0.10.2
  followers are not supported.

- **2026-12-03 — Archify diagrams refreshed at HEAD.**
  Updated the five tracked `docs/*.html` Archify artifacts against revision
  `8ed6108`: the Kubernetes diagram now covers LedgerService, the embedded
  ledger console, six ledger targets and order-system start/pause; the
  order/clearing diagram records all six ledger-enforced targets while keeping
  clearing/projector design-only; the engine and thread diagrams record wire
  v7, follower-linearizable reads and EventService; the historical-bars diagram
  was regenerated at the current revision. The runtime topology was rebuilt from the
  older four-node candidate as a three-voter cluster (quorum 2/3, fsync-every-append)
  and checked in as `docs/matchengine-raft-runtime.html`, replacing the four-voter
  `docs/matchengine-raft-runtime.png`. The matching PNG exports were regenerated
  from the final HTML through the Viewer's own PNG export; the architecture export is
  `docs/matchengine-raft-architecture.png`. All finalize validate/deliver/check/
  browser-check gates passed; visual route review remains advisory.

- **2026-12-03 — Order-system start/pause in the control plane.**
  Added `POST /api/v1/order-systems/{name}/start` and `/pause`. Pause scales
  the stateless order shards to zero and drops the HPA; start clears
  `spec.paused`, restores the configured replica floor/HPA and is reflected as
  `OrderSystem.status.phase=Disabled` or `Ready`. Upgrades remain refused while
  paused. The **order systems** GUI rows now show **start**/**pause** next to
  **upgrade** (upgrade disabled while paused). Live `operator-v121`; the orders
  cell was started from the new action and is `Ready 1/1`, the ledger console
  is 200, and the external Python load client has stopped (0 order POSTs).
  Control-plane suite 270 tests.

- **2026-12-03 — Ledger scaling design and #43.**
  Added `docs/LEDGER_SCALING.md`, comparing TiKV's disk-backed Regions,
  RocksDB/raftdb, PD scheduling, MVCC/2PC and SST snapshots with the current
  in-memory maps and full-state snapshots. It documents the durable-state
  options (RocksDB under the existing Raft vs TiKV/TiDB as the system of record
  with a stateless ledger), cross-Region 2PC and hot-account tradeoffs,
  retention/admission, snapshot/WAL guardrails and a phased migration. Tracked
  as P1 #43 at rank 7; related work remains #41 (apply/RPC performance) and
  #38/#39 (projection and HA).

- **2026-12-03 — Ledger OOM/503 recovery and memory floor.**
  A sustained `Python-urllib/3.9` order-entry client drove the ledger past
  ~210k replicated commands. The 512 MiB voter limit OOMed during startup WAL
  replay; all three voters entered `CrashLoopBackOff`, the pinned console
  Service had no ready endpoint, and the console returned 503. The lab cell was
  reset (disposable state), the `LedgerService` voter budget was raised to
  1 GiB request / 4 GiB limit (also the renderer and manifest default), the
  recovery steps were added to `docs/RUNBOOK.md`, and `ledger/README.md` now
  explains snapshot+WAL startup memory sizing. The ledger cell was reset to a
  clean disposable state (`seq 9`, no orders or holds, user 1 reseeded); the
  console is back at 200 with `3/3` voters. The order desk is intentionally
  paused (`OrderSystem` paused) because the external Python load client was
  still issuing ~6 orders/s; the client must be stopped before unpausing the
  BFF or it will flood the fresh cell again. Control plane is
  `operator-v120`.

- **2026-12-02 — Ledger operational console and amend-rejection repair.**
  The ledger status listener now serves an embedded `/console/` WebUI and JSON
  API alongside `/health`, `/ready` and `/metrics`: node and cluster snapshots
  with peer status, Raft term/log/applied/snapshot/replication, account rows,
  order intents, holds, outbox records and per-target ingestion cursors.
  Guarded actions cover leadership transfer (forwarded to the current leader),
  local snapshot, local log purge, order-sequence rebind and ledger-hold
  release. `LedgerService.spec.consoleHost` renders an Ingress to a pinned
  `ledger-ha-console` Service (pod 0) so consecutive browser requests describe
  the same node; the service also exposes the status port, and the
  NetworkPolicy admits `ingress-nginx`. The live lab console is
  `http://ledger.match-eu-1.example/console/`. The Ledger and Orders tabs had
  been missing their checked-tab panel rules, so they rendered nothing; the
  selectors and asset no-store headers were added in v17. The Accounts panel
  now hides `external`/`fee`/`suspense` rows by default behind an **Internal
  accounts** toggle and documents that `external` is the deposit/withdrawal
  boundary, not a user. The console's rebind action
  repaired the order intent corrupted by the earlier rejected-amend path
  (target 13, sequence 2711963 -> 2711962), after which a direct engine cancel
  released its 1 GBP hold. The BFF now detects a rejected amend event instead
  of confirming the amended terms, so a rejected amend leaves the live order
  and hold untouched. The ingestor now ignores unbound cancelled/expired
  lifecycle events, which let the last BTC/USDT legacy book (20 pre-intent
  orders) be cleared without stalling target 11, and the console released the
  final dangling 0.5006 USDT hold. Live ledger `arm64-v20`, BFF `arm64-v23`,
  control plane `operator-v121`; ledger suite 55 tests, order-system suite 58
  tests, control-plane suite 269 tests.

- **2026-12-02 — All desk symbols ledger-enforced and cancel dispatch deduped.**
  The live OrbStack `OrderSystem/orders` now sets `requireLedger: true` and
  carries `ledgerAddr`/`ledgerTarget` on every target: btcusdt 11, eurusd 12,
  gbpusd 13, eurgbp 14, nzdusd 15 and eurchf 16. The disabled audusd/usdjpy
  deployments were removed from the target list until their engines exist.
  `scripts/cancel-engine-orders.py` cleared the pre-intent books (11,031
  eurusd, 3,862 gbpusd and the smaller books) before each ingestor started at
  the engine tail; user 1 was seeded with every desk asset and all six targets
  now reject insufficient funds before the engine write. Cancel and amend
  dedupe keys are shared by the inline BFF and the standalone outbox
  dispatcher, so the recovery worker's duplicate attempt is deduped by the
  engine instead of emitting a second cancel. The ledger ingestor
  treats a rejection for an already-terminal order as a no-op instead of
  stalling the target forever, keeps a live order open when the engine rejects
  a cancel/amend, and resolves an amended event by its new sequence when the
  inline BFF has already moved the mapping. The BFF uses the ledger intent's
  current terms for cancels and amends, so a stale UI price cannot poison the
  engine key, and a rejected placement releases its hold without binding the
  sequence. Live BFF `arm64-v21`/ledger `arm64-v13`; order-system suite 58
  tests, ledger suite 54 tests, control-plane suite 269 tests.

- **2026-12-02 — Trading-terminal cancel/amend correctness.**
  Cancel and amend dedupe keys now include the order identity the caller is
  acting on. A prior cancel at a stale price used `cancel:<sequence>` and the
  engine replayed that rejection forever; the key now includes side and raw
  price. Amend now includes side, current price, sequence, ledger intent and
  the requested terms, so a corrected retry after a stale-price rejection is a
  new request while an identical retry still dedupes. The BFF state display is
  newest-sequence-first before the 200-row cap; a price/volume-increasing amend
  re-inserts under a new sequence and previously disappeared from the first-200
  window. The terminal surfaces rejected cancel/amend events in the warning
  banner instead of closing silently. Live: BFF `arm64-v18`, terminal
  `arm64-v10`; a wrong-price amend rejected, the corrected retry amended, and
  the new sequence appeared at the top; a BTC/USDT ledger amend moved the hold
  and cancelled cleanly. Order-system suite 58 tests, terminal type-check
  clean.

- **2026-12-02 — LedgerService CRD and control-plane management.**
  Added the ninth `matching.io/v1` kind, `LedgerService`, with the manager API
  (`GET/POST /api/v1/ledger-services`, detail, manifests, scale, upgrade and
  `GET /api/v1/images?ledgerService=`), a **ledger** GUI view, CRD/backup/RBAC plumbing and a
  deterministic renderer. The operator applies the voter StatefulSet (one PVC per voter), API and
  headless Services, PDB, production-safe NetworkPolicy, one ingestor per target and one dispatcher;
  it writes phase/ready/leader/term/seq status and rolls stale voters one at a time, followers
  first. The adopted OrbStack cell is `ledger-ha` (`ledger-service.yaml`, `instancePrefix: ledger`):
  status Ready 3/3, leader `ledger-ha-0`, seq 95, account `BTC 16.00001` preserved; the manual
  ingestor/dispatcher were removed and the duplicate dispatcher churn from the first adoption pass
  was fixed by scoping rollout pods to the StatefulSet owner. Control-plane tests 266, fmt/clippy
  clean; manager/operator image `operator-v115`.

- **2026-12-02 — Engine #42 leader read offload and follower reads.**
  Added gRPC `ReadLinearizable` and a leader-only `GetLinearizer`; a follower fetches the leader's
  linearizer, waits for its local applied state, then serves the value without a leader data read.
  The same anchor lets a follower serve `EventService.StreamEvents` from its local event window.
  gRPC `Read` now accepts `min_applied_index` and serializes JSON after releasing the state-machine
  lock. The order BFF prefers a non-leader `engineMembers` address for periodic state/book polls
  and passes its last successful write index; a follower that cannot apply the barrier in 2s is
  bypassed in favour of the leader. The ledger ingestor may point at a follower (an older node's
  `failed_precondition` still triggers the leader reconnect). Tests: 3-voter gRPC follower read,
  follower event stream and leader-anchor counters; 3-voter BFF read-member write/barrier test.
  The same policy is implemented on the ledger service: every query RPC accepts `min_seq`, the
  client tracks the `seq` watermark from writes/account views, and `LedgerReadMode::PreferFollower`
  lets the BFF serve balances from the configured voter with a leader redirect only on a barrier
  miss; order status and cancel/amend sequence resolution stay leader-pinned. A 3-voter test reads a
  follower after the leader and another voter stop. Ledger suite 50 tests. Live OrbStack: engine
  `k8s-nats-arm64-v9` (all active shards), ledger `arm64-v10` (3/3 plus workers) and BFF `arm64-v15`
  rolled; a BTC/USDT buy placed and cancelled through the BFF moved the ledger hold and released it,
  and the BFF held a follower engine gRPC connection plus a separate ledger Service read
  connection. Benchmarking the state-poll load remains open.

- **2026-12-02 — Ledger #37 dispatcher claim/lease and leader-aware ingestion.**
  Added a leader-only `ClaimOutbox` RPC and a `LedgerClient` redirect path. The dispatcher claims a
  page with a short advisory lease (`--worker-id`, `--lease-ms`), renews its own claim, and leaves a
  crashed replica's records reclaimable after expiry; leases are process-local and excluded from the
  canonical snapshot so a failover never carries a stale claim. The claim is scoped to the worker's
  `--engine` targets and falls back to `PendingOutbox` during a rolling upgrade. Two dispatcher
  replicas now share one pending record exactly once in `dispatch_e2e`, and the single-node suite
  covers exclusivity, renewal, target scoping and expiry. The gRPC ingestor now asks the engine's
  `NodeStatus` for the new leader on `failed_precondition`/`unavailable` and reconnects before
  retrying a page. Ledger suite 48 tests, fmt/clippy clean. Built `matchengine-ledger:arm64-v9` and
  rolled all three voters (OnDelete, waiting for each replacement) plus the ingestor/dispatcher;
  `BTC 16.00001`, `seq 90` survived, and the dispatcher recovered from a cached deleted leader by
  falling back to the Service.

- **2026-12-02 — Ledger #39 production NetworkPolicy and rolling restart.**
  Split the ledger cell NetworkPolicy into a production-safe base with no broad node CIDR and an
  OrbStack-only `ledger-ha-lab.yaml` overlay; the base now admits the monitoring namespace to the
  status listener (7102). Applied both live and kept all three `/ready` probes green. Added
  `rolling_restart_keeps_the_cluster_writable` and
  `partitioned_leader_steps_down_and_rejoins` to `ledger/tests/cluster.rs`: the first restarts both
  followers and the leader on their old Raft addresses, writes through every window and asserts all
  voters converge; the second isolates the leader in both directions, has the two followers elect
  and commit, then heals the partition and requires the old leader to rejoin as a follower and catch
  up. Ledger suite: 46 tests, fmt/clippy clean. Remaining #39: stateless-tier HPA
  (the dispatcher now has #37's advisory claim/lease; the ingestor needs a per-target lease) and DB
  failover (needs the #38 projector).

- **2026-12-02 — Ledger #39 admin RPCs, status listener, 5-voter and quorum evidence.**
  Added gRPC `Init`/`AddLearner`/`ChangeMembership`/`TransferLeader` (plus the peer
  `TransferLeader` RPC) and the matching `ledger-cli` commands; added the optional `--status-addr`
  listener with `/health`, `/ready` and `/metrics` (Raft term/log/applied/snapshot/leader/voters/
  state plus `ledger_seq` and balance-row/hold/order/outbox counts) and switched the `ledger-ha`
  probes from TCP to HTTP. Added the `min_seq` read barrier and a follower→leader client redirect
  test. Built `matchengine-ledger:arm64-v5` and rolled all three `ledger-ha` voters one at a time
  with `OnDelete`; every voter reported ready and the account survived (`BTC 16`, `seq 8`).
  Added `k8s_control_plane/deploy/ledger-ha5.yaml` (five voters, ports 7200/7201/7202, PDB 3) and
  validated 5/5 bootstrap and a live `transfer-leader` from voter 0 to 3; the optional cell was then
  removed to save lab resources. Added cluster tests for quorum-loss
  fail-closed/recovery and an injected uncommitted WAL tail that must be truncated by the committed
  entry. Ledger suite: 44 tests, fmt/clippy clean. The OrbStack lab then moved to 3-voter groups to
  save resources: every `SymbolShard` is `spec.replicas: 3` (members 3, Ready, `walFsync: every`),
  the 5-voter ledger cell and its PVCs were deleted, and the 3-voter `ledger-ha` was rolled to
  `arm64-v6` with the status counters while preserving `BTC 16`, `seq 8`. Rebuilt the BFF as
  `matchengine-order-system:arm64-v14`, moved the `btcusdt` target to
  `ledger-ha.match-eu-1.svc.cluster.local:7100`, and moved the ingestor/dispatcher into
  `ledger-ha.yaml`; verified ledger-backed place/cancel holds and a fresh maker/taker fill, then
  deleted the single-voter `ledger` Deployment, Service, PVC and `ledger.yaml`.
  Remaining #39 at that point: the production node/CNI NetworkPolicy overlay, HPA on stateless tiers
  and partition/rolling-restart/DB-failover drills; the first two were closed in the next entry.

- **2026-12-02 — Three-voter ledger HA StatefulSet and leader-aware redirects (#39).**
  Added `k8s_control_plane/deploy/ledger-ha.yaml`: a three-voter `ledger-ha` StatefulSet on ports
  7100/7101 with one PVC per voter, `podManagementPolicy: Parallel`, retained PVCs, a headless
  Service with `publishNotReadyAddresses`, an API Service selecting every voter, a PDB
  `minAvailable: 2`, preferred anti-affinity/topology spread and a NetworkPolicy. Only ordinal 0
  calls `--init`; the other voters receive the initial membership from the leader. Added the
  leader-aware `LedgerClient` and API-address redirect: the API server maps the leader's Raft host
  to the cell's uniform API port, and the client re-dials and caches the leader for writes and
  reads. Tests: mock follower → leader redirect and cache (1), plus the existing 3-voter cluster
  suite. Live OrbStack: seed through the multi-voter Service; deleted the leader pod, which
  recreated on its PVC and all three voters became Ready; a direct follower deposit redirected to
  the leader and replicated to all three (`BTC 10 -> 16`, `seq 6 -> 8`); PDB allowed one voluntary
  disruption. The lab NetworkPolicy allows the OrbStack `192.168.194.0/24` node/pod CIDR for
  kubelet probes and same-node traffic; production must replace it. The single-voter `ledger`
  cell was still the order-system integration target at that point; it has since been removed in
  favor of `ledger-ha`. Remaining #39: 5-voter profile, read
  policy/`min_seq`, membership/bootstrap RPCs, `TransferLeader`, transport metrics/health and
  quorum-loss/log-reversion evidence.

- **2026-12-02 — Ledger Raft streaming transport and role-specific channels (#39).**
  Added bidirectional `AppendStream` to the ledger Raft proto/client/server
  (`RaftNetworkV2::stream_append` + `Raft::stream_append`) with an in-flight counter so an idle
  heartbeat does not time out. Added role-specific replication/heartbeat/snapshot channels and
  profiles, server HTTP/2 stream/connection windows and keepalive, 64 MiB message limits,
  `RPCOption`-driven snapshot chunk sizing (8 MiB cap), and a 5 s bounded gRPC drain followed by
  abort so a long-lived stream cannot hold shutdown. The 3-voter test config moved to production
  500/1500 timings; leader-kill, place/fill/cancel and learner snapshot-install tests pass.
  Ledger 27 lib + 3 cluster + 1 ingest + 1 dispatch + 5 single-node tests pass; fmt/clippy clean.
  Remaining #39: read policy/`min_seq`, membership/bootstrap RPCs, `TransferLeader`, transport
  metrics/health, quorum-loss/log-reversion evidence and the 3/5-voter StatefulSet.

- **2026-12-02 — Terminal ledger wallet with Binance `Avbl`/`Max` (#37).**
  Added `GET /demo/api/assets?target=&user_id=` to the order BFF. It reads the ledger
  `GetAccount` for the target's base/quote assets and returns Binance-shaped balances
  (`{ asset, free, locked }`, with `free` = ledger available and `locked` = held) as exact
  `Fixed` decimal strings. A target without `ledgerAddr` reads the selected pair's base/quote
  through the first ledger-enabled target's client and merges in that target's pair, so the wallet
  can show GBP/USD and BTC/USDT together; `enforced` stays false for that symbol.
  The trading terminal polls it with the 1 s desk state and renders a Wallet panel
  (Total/Free/Locked) plus the ticket `Avbl` line for the spend asset (quote on a buy, base on a
  sell) and a `Max` button that floors to `base_lot` for base-volume orders or the quote precision
  for quote-volume orders. Also fixed the post-write state refresh to pass `user_id`, so a write no
  longer briefly replaces the per-user view with the all-user snapshot. Live-verified on OrbStack
  with user 1 on BTC/USDT (`9 BTC`, `1,050,005 USDT`): a `Max` buy of `20.998 BTC` at `50,005`
  froze `1,050,004.99 USDT`, the wallet showed it under Locked while free dropped to `0.01`, and the
  cancel released it. The lab ledger was seeded with GBP/USD (`10,000` each for users 0-999), and
  the default GBP/USD screen showed GBP/USD alongside BTC/USDT. Deployed as
  `matchengine-order-system:arm64-v13` and `matchengine-trading-terminal:arm64-v8`; screenshots
  `docs/trading-terminal-wallet.png` and `docs/trading-terminal-wallet-gbpusd.png`.
  Order-system 54 and ledger 37 tests pass, with fmt/clippy clean.

- **2026-12-02 — OrbStack #37 integration test, gRPC-only fixes and ledger lab cell.**
  Deployed the enforcement stack to OrbStack: engine shards `fx-eu-01`, `fx-sup-01` and
  `me-btcusdt` on `matchengine-raft:k8s-nats-arm64-v8` (`fx-eu-02` remains Reserved), ledger
  `matchengine-ledger:arm64-v3`, order BFF `matchengine-order-system:arm64-v9`, manager/operator
  `operator-v110`. The operator reconciled the dedicated `me-btcusdt-leader` Service with the gRPC
  port (`21001` + `22001`) and the shard NetworkPolicy admitting `match-ledger` on `22001`. The
  ledger was seeded with 1,000 users × 10 BTC / 1,000,000 USDT (2,000 deposits, idempotent on
  re-run), the ingestor bootstrapped at the engine tail `8820:0` and the `btcusdt` target ran with
  `ledgerTarget: 11`. Live evidence: a 1 BTC buy at 50,005 froze exactly 50,005 USDT; a crossing
  sell at 50,000 filled at 50,005 and moved user 0 to 11 BTC / 949,995 USDT and user 1 to 9 BTC /
  1,050,005 USDT with the hold released; a 0.5 BTC cancel released its hold; the cursor advanced
  `8822 → 8823 → 8825`. After the ledger v3 restart the cursor and balances were unchanged and the
  ingestor restored `8825:0` (no tail jump); a second 0.1 BTC round-trip settled 5,000.5 and moved
  the cursor to `8827:0`, matching the engine tail. Two defects were found and fixed: the order
  BFF gRPC client used tonic's 4 MiB decode default, so the 4.8 MB eurusd full-book read failed
  (`order_system/src/engine_grpc.rs` and the ledger clients now use 64 MiB); and
  `ingestor --start-at-tail` called the engine's HTTP `/events/status` even though the shard
  policy only admits the gRPC port, so `GrpcEventSource::tail` now uses
  `MatchEngineApi.EventsStatus` for the default transport. The BFF made zero HTTP `/write` or
  `/events` calls; the only engine HTTP event log was the operator's own tail probe. Verification:
  engine `fmt` and 358 tests, order-system 54, ledger 37, control-plane 247 lib plus integration
  tests, and all four fmt checks pass. Lab caveats: the ledger is a single voter outside the
  renderer, `fx-eu-02` is Reserved so `audusd`/`usdjpy` return `503`, the live 202-timeout and
  `Σ user + clearing = 0` probes were not forced (unit/cluster coverage only), and the ingestor's
  leader Service channel follows pod restarts but can pin a demoted leader until the connection
  resets. No commit or push.

- **2026-12-02 — Ledger scale-out investigation: user-range cells, not asset/symbol shards.**
  Clarified `docs/spot/IN_MEMORY_ASSET_MANAGEMENT.md` §5.4.1/§6.2/§11.5 and
  `docs/spot/LEDGER_RAFT_IMPLEMENTATION.md`: the v1 ledger stays one Raft cell; the scale-out key is a
  contiguous user range (D7), with pre-trade holds, per-cell clearing accounts and projector
  reconciliation. Per-asset sharding is for custody/treasury, per-symbol for derivative
  positions/margin, not for spot balances. Open: a `SettleBatch` throughput benchmark, a stored
  user→cell mapping, and a durable match-event bus before running many cells.

- **2026-12-02 — Order-system and clearing enforcement integration, gRPC internal APIs (#37, partial).**
  Added the trusted-service `MatchEngineApi` on the engine gRPC listener (`Write`, `Read`, `Events`,
  `EventsStatus`, `NodeStatus`) with the same edge validation, symbol guard, intake timestamp and
  admission limit as the JSON routes. The order desk now uses a leader-aware gRPC engine client and,
  when a target has `ledgerAddr`/`--ledger-addr`, reserves spot funds with `PlaceIntent`, binds the
  engine sequence and leaves ordered event application to the ledger ingestor; a rejected amend
  releases its delta, while a cancel stays pending until a terminal event. The `dispatcher` binary
  drains committed intents after a BFF crash. `MATCHENGINE_HTTP_WRITES=0`
  refuses order mutations on JSON `/write`/`/write_batch` while keeping `ConfigureSymbol`; the ledger
  `ingestor` remains the stateless clearing worker over gRPC `StreamEvents` and `LedgerApi`. The
  intent now carries the complete engine order (`wire`/snapshot v4). Tests: engine gRPC service (2), order-system gRPC client
  (1), order-system ledger intent flow (1), dispatcher recovery e2e (1) and the full
  engine/order/ledger suites. The `202` unknown-outcome response and
  `GET /demo/api/orders/{intent_id}` status polling are implemented; the ledger parks a fill that
  races a pending amend (`fill_during_pending_amend_is_parked`), and
  `three_voters_accept_place_fill_and_cancel_across_failover` proves the intent lifecycle spans a
  leader kill. Remaining: dispatcher claim/lease, per-target clearing leases/HPA and network identity
  enforcement.

- **2026-12-02 — Ledger fill ingestion, settlement and clearing (#36).**
  Added `ApplyEngineEvents` and `SettleBatch`; a replicated `(target, engine_id)` cursor, a
  `(target, engine_sequence)` order index, and settlement-id dedupe. `SettleBatch` stages a clone so
  all fills post or none do. The ingestor reads gRPC `StreamEvents` (postcard pages) or JSON
  `/events`, validates exact notional/fees, converts to compact `EngineEvent`s and submits one
  atomic page command. Unknown fill sequences, `notional_overflow`/fee overflows and an expired cursor
  stop the page without advancing the cursor; the worker logs and retries. CL1 runs in the ledger
  process (`--engine-addr`, `--engine-id`, `--target`), and the standalone `ingestor` binary covers
  CL2/clearing-side submission; `GetOrderBySequence`/`GetCursor` expose the state. Wire/snapshot
  version 3. Tests: 27 unit (ingestion/batch/cursor/lifecycle), 5 single-node/API, 1 real-engine→gRPC
  `StreamEvents`→ledger e2e, 2 cluster. Not implemented: a separate clearing policy service, a
  dead-letter/quarantine store (current behavior is blocking retry), dispatcher and PostgreSQL
  projector.

- **2026-12-01 — Ledger order intents, holds and lifecycle (#35).**
  Added atomic `PlaceIntent` (reserve + `OrderIntent` + submit outbox in one Raft entry), scoped
  `(user, target, client_key)` idempotency, `CancelIntent`/`AmendIntent` with delta reserve and
  `ConfirmAmend`/`RejectAmend`, `BindOrder`/`RejectOrder`/`CancelOrder`/`ExpireOrder`, and
  `SettleFill` for both maker and taker with fee/rebate postings, partial fills, price-improvement
  release and `(engine_id, log_index, ordinal)` dedupe with a payload hash. Added `GetOrder` and
  `PendingOutbox` gRPC queries; wire/snapshot versions move to 2 because the command enum and
  canonical snapshot changed. Tests: 10 state/lifecycle tests including a 500-step randomized
  invariant run, 4 single-node/API tests including a fill + snapshot restart, and the existing
  three-voter cluster test. Not yet wired: engine event ingestion, dispatcher, PostgreSQL projector
  and an asset registry.

- **2026-12-01 — Ledger service foundation: Raft, gRPC, snapshots and binary (#35–#41 opened).**
  Added the standalone `ledger/` crate and design/implementation docs. The implemented slice includes
  OpenRaft 0.10 `LedgerTypeConfig`, fixed-width `Copy` commands/responses, a double-entry
  `LedgerState` with deposits, withdrawals, reserves, releases and transfers, `FxHashMap` apply and
  canonical snapshots, direct reuse of `matchengine_raft::store::LogStore`, persistent state-machine
  snapshots, gRPC `Submit`/`GetAccount`, unary Raft AppendEntries/Vote/PreVote, chunked
  `InstallSnapshot`, a 3-voter leader-kill test, a forced-snapshot late-learner test and a node
  binary. The postcard wire benchmark is 33 B / 17.2 ns encode / 16.5 ns decode versus JSON 98 B /
  110.6 ns / 243.2 ns. Tests: 2 unit + 3 single-node/API + 2 cluster; fmt/clippy pass. Not yet wired:
  intents/outbox, engine/clearing ingestion, dispatcher, PostgreSQL projector/reconciler,
  control-plane rendering, authorization and batched/streaming RPC. Commit `f93f461`.

- **2026-12-01 — Production history schema, HA and network contract (#6).**
  `--tdengine-auto-create=false` now runs a read-only verification path instead of DDL: database
  precision/KEEP/replica/vgroups/cache, required columns/tags on every stable and symbol child table,
  and `bar_meta.schema_version`. `MarketDataHistory` gained `replica`, `vgroups`, `keepDays`,
  `autoCreate`, `leaseApiCidr` and `leaseApiPorts`; the renderer emits the TDengine flags and adds
  `matching.io/role: market-data` to history pods so the HA NetworkPolicy selects them, and its
  TDengine egress rule matches both the lab `app: tdengine` pods and the HA
  `matching.io/role: market-data-history` StatefulSet. Lease writer egress can be pinned to an API
  CIDR/ports, with the lab fallback retained when unset. UTC `1d`/`3d` rollups now use fixed
  `INTERVAL(24h)`/`INTERVAL(72h)` instead of calendar units, open gap notices are re-appended daily
  so they outlive `KEEP`, and database/symbol identifiers reject leading digits and reserved TDengine
  words. Verified live against TDengine 3.3.6.13: the gated exactness test, a read-only verification
  against the lab `market_bars` schema, `/klines` 24h windows and both TDengine gated tests pass;
  service suite (102 lib + 28 history + 27 WS) and control-plane tests (247 lib + integration) pass,
  as do fmt/clippy. Deployed as `matchengine-marketdata:history-arm64-v24` and
  `matchengine-k8s-control-plane:operator-v108`; all five services reconciled with the new flags and
  role labels. A live writer test with `autoCreate: false`, `vgroups: 1`, `replica: 1`,
  `keepDays: 3650` and a scoped Lease API rule verified the existing schema without DDL, acquired
  its Lease and kept writing exact bars; `/ready` stayed `200`, WS depth updates and Ping/Pong
  worked, and subscription metrics returned to zero. The lab CR was then restored to its permissive
  defaults (`autoCreate: true`, fallback egress) so a future database reinstall still bootstraps.
  Remaining: production CRs must set `replica: 3`, `autoCreate: false` and explicit API
  CIDR/ports; the lab keeps the fallback.

- **2026-12-01 — `history-arm64-v23` deployed to the OrbStack lab for integration testing.**
  All five `MarketDataService` CRs (`fx-eu-01`, `fx-eu-02`, `fx-sup-01`, `me-btcusdt`,
  `global`) now run v23 and report `Ready`/1 replica. The v21 deployment exposed two integration
  defects that the unit suite missed, both fixed before v23:
  `decode_nats_frame` compared the NATS subject number directly with the canonical wire stream, so
  feeds with `stream_base=2011` (nzdusd/eurusd status and depth frames) were rejected as semantic
  mismatches; it now maps `subject = base + (canonical - 2001)`. The per-connection `StreamMap`
  forwarder also dropped its guard before its receivers on abort, leaving zero-receiver registry
  keys; stream drop order and a `try_subscribe` prune now make `streams`/`subscriptions` return to
  zero after close.
  Integration checks: all CRs Ready; nzdusd frames accepted on base 2011; gbpusd and btcusdt
  `/klines`/`/bars` serve exact values with `seq`/`rev`/`f`/`L`; live WS depth, Ping/Pong and
  subscribe/unsubscribe pass; a close returns both registry metrics to zero; `bar_gaps` has
  `i`/`reason`/`detail`. `fx-eu-01` had a pre-existing 7.3 MB stale gbpusd spool that exceeded the
  120 s startup probe and crashlooped; the files were archived under
  `/tmp/market-data-spool/archive-gbpusd-*` (local backup in `/tmp/fx1-spool`) and the pod then
  started and served gbpusd. Full service suite (100 lib + 27 WS + 25 history), fmt and clippy pass.
  The CRs remain on v23; no commit was made.

- **2026-12-01 — WebSocket/API abuse bounds before the 4,096 tier (#4).**
  Connection admission now reserves a slot with a CAS permit before the handshake and records
  accepted/rejected counters. Session writes, pings, pongs and closes are bounded by a configurable
  timeout; a full/byte-heavy outbound queue waits for a slot to enqueue `1013` instead of silently
  leaking the session. All inbound frames count toward the 5/s limiter; client Ping gets Pong and
  binary/continuation frames close with `1003`. The registry enforces a process-wide receiver budget,
  kline subscriptions are limited to configured intervals, and one multiplexed forward task now
  serves every subscription on a connection. The snapshot requester uses a bounded 64-entry queue
  with per-symbol client debounce (startup/recovery requests bypass it). Per-connection and global
  queued-byte budgets cover forwarders, control responses and kline snapshots. `/bars` clamps an
  explicit range to `limit`, gap lookups query only overlapping rows, every TDengine REST response is
  capped at 32 MiB, and history flushes are `batch_rows`-chunked. Tests cover atomic admission, byte
  budgets, all-frame limiting, the global subscription cap, Ping/Pong, binary rejection and snapshot
  coalescing. A 4,096-client exact fan-out run delivered 409,600/409,600 frames (31.4 ms feed,
  194.6 ms drain, zero errors/EOFs/closes). The 4,096 × 1,024 stream combination is intentionally
  rejected by the global receiver cap; broader capacity remains #18. Working tree only; not
  committed.

- **2026-12-01 — Feed semantic identity and critical-task supervision (#5).** Startup now rejects
  duplicate symbol ids, duplicate or mismatched sources and unsafe NATS subject prefixes. Every
  decoded frame is checked before dedupe/apply: a frame for another configured symbol is ignored as
  shared-transport traffic, while an unconfigured `symbol_id` or a stream/body mismatch increments
  a metric, marks the symbol's `semantic_error` and makes `/ready` fail until restart. Feed tasks,
  the history writer/spool/REST tail and the HTTP task register drop guards; a task that exits or
  panics while the service is running makes `/health` return `503`, `/ready` include the failed
  task, and the binary exit so Kubernetes restarts the pod. `/ready` now exposes task health and
  per-symbol semantic state. Tests cover unconfigured/foreign ids, stream/body mismatch, feed-task
  exit, panic supervision, duplicate/mismatched startup and NATS prefix validation. Full service
  suite (95 lib + 24 WS + 25 history), fmt and clippy pass. Working tree only; not committed.

- **2026-12-01 — Historical provenance, repair and query contract (#16) completed.** Rollups keep
  row-coherent first/last trade pairs; the writer publishes a persisted repair floor and
  `/bars?since=` returns `410`/`X-Bar-Oldest-Seq` below it. `bar_gaps` now carries interval, reason
  and detail (idempotent `ALTER STABLE` upgrade; legacy rows decode as feed-wide), so a 1s hole no
  longer blocks a 1m/5m read, while feed-wide losses still block every interval. Native `/bars`
  fails closed with `409` and `X-Bar-Open-Gaps`; `/klines` deliberately keeps the Binance-shaped
  dense array and exposes the same overlap in that header. Live and replayed kline frames carry
  additive `k.seq` (engine `market_seq`) and `k.rev` (history revision). Regression coverage adds
  interval-scoped gap reads, Binance `/klines` header behavior, live payload provenance, the
  legacy-gap read fallback and a real TDengine 3.3.6.13 gap-schema migration test. Full service
  suite (90 lib + 25 history + 19 WS) and fmt/clippy pass; image rollout remains part of #2.
  Working tree only; not committed.

- **2026-12-01 — History writer fence and exact recovery (#3) implemented.** `bar_state` gained a
  monotonic `fence BIGINT` (existing stables are upgraded with `ALTER STABLE`), startup allocates
  `max(fence)+1`, and every bar upsert runs `upsert_fenced` with a pre/post durable-fence check. A
  stale writer gets `PermissionDenied`, clears pending/blocked work through `fence_out`, holds
  finality non-authoritative and requires a restart. Writable history is rendered as one replica
  with `strategy: Recreate` and an HPA capped at one. The REST tail returns
  `BackfillOutcome { written, complete, resume_from_us }`, follows Binance `/api/v3/klines`
  inclusive-`endTime`/short-page pagination, and tracks a cursor per `(symbol, interval)` so a page
  cap resumes at the first unprocessed window. REST and live writes share a per-symbol merge lock
  across the existing-row read and upsert; spool replay streams day files and repairs a complete
  unterminated record or truncates a torn tail; audit/gap/revision rows use a strictly increasing
  process-wide microsecond allocator. Regressions: `page_cap_reports_the_first_unprocessed_window`,
  `rest_waits_for_the_symbol_merge_lock_before_touching_the_store`,
  `spool_repairs_a_torn_tail_on_open`, `spool_replay_ignores_a_torn_tail_without_startup_repair`,
  `spool_repair_keeps_a_complete_unterminated_record`, `audit_timestamps_are_strictly_increasing`,
  `stale_writer_fence_is_rejected`, `stale_writer_fence_is_rejected_before_the_insert` and
  `fencing_clears_pending_and_holds_finality`. Service 85 lib + 3 main + 1 archive + 19 history +
  19 WS tests pass; k8s-control-plane 247 tests, fmt and clippy pass. Live validation on OrbStack
  (`matchengine-marketdata:history-arm64-v18`, `me-btcusdt-marketdata`): `ensure_schema` added
  `bar_state.fence`; the writer started at fence 1 and reported authoritative finality; inserting a
  higher fence 99 made the next upsert log `history writer fenced; restart required` and
  `/history/status` immediately held finality (`input_incomplete=true`); a pod restart read fence 99,
  allocated 100, and returned `authoritative_finality=true`. A subsequent fill advanced the durable
  cursor from 8814 to 8816 and served its kline. That first pass ran on the older `operator-v105`,
  so `/tmp` was an emptyDir and the intermediate fill at log 8815 could not be replayed. The operator
  was then rolled to `operator-v106`, the `TradingTerminal` CRD was applied, and the matching RBAC
  (including PVC create/update) was applied: all four writable services were rolled to
  `history-arm64-v18` and now run one `Recreate` replica with HPA max 1 and bound 1 Gi
  `ReadWriteOnce` history-spool PVCs; `global` stays read-only. On btcusdt, the writer created
  `/tmp/market-data-spool/btcusdt/<writer>.trades` on the PVC; deleting the pod immediately after a
  fill replayed it from the spool, stored the bar and advanced the durable cursor to 8818 with
  `authoritative_finality=true`. Fence, PVC and spool replay are live-validated; a true two-writer
  split-brain drill remains. Working tree only; not committed.

- **2026-12-01 — Queue re-prioritized for OrbStack-lab validation.** Stable IDs retained; added
  `Rank`, `Class` and `Lab` columns and reordered the active queue around lab-validatable
  functional/data-integrity defects, then WebSocket performance/DoS and security depth, then
  rollout/evidence. #1 stays rank 1 as the only P0 security gate. #16 was promoted to P1 and
  #31/#33 to P2; #8 is now lab-ready for a 3-pod NATS test instead of blocked. Blocked
  production gates (#9/#10), deferred gateway (#12) and docs/optional work moved below the
  lab-validatable items. #22 left the active table (done; details above). The new "First OrbStack
  passes" section records the concrete validation route for the top items. No code changes;
  working tree only; not committed.

- **2026-12-01 — Engine feed completeness (#22, U9 residual) implemented.** `BarAgg` now seeds
  `last_live_ms=0`, so the first fill of a window publishes a live BAR immediately and a
  single-fill window no longer waits for a later fill; the 1 Hz live-bar gate is unchanged and
  the feed still has no timer. `StateMachineStore` now emits one tap frame for every mutating
  market request, including parked stops and no-op purges that produce no event and no depth
  journal entry, and the processor always publishes exactly one `DEPTH_DELTA` per frame (empty
  when no visible level changed). `market_data_system`'s `DepthWindow` advances its sequence
  range on an empty delta without marking the window changed, so no empty WS frame is emitted
  and the next `(U, u)` remains contiguous. Regressions: `first_fill_of_a_window_publishes_a_live_bar`,
  `every_frame_publishes_a_depth_delta_even_without_depth_changes`,
  `parked_stop_publishes_an_empty_market_frame`,
  `empty_depth_updates_keep_the_range_without_a_frame` and
  `empty_depth_messages_advance_contiguity_without_a_frame`; the wire round-trip and byte
  assertions now cover an empty `DepthDelta`. Engine 239 lib + 106 cluster tests,
  service 75 lib + 3 main + 1 archive + 19 history + 19 WS tests, fmt and clippy pass. No wire
  bump; bar `q` remains #34. Working tree only; not committed.

- **2026-12-01 — `MARKET_DATA_PLAN` reviewed against code; residuals queued, no code changes.**
  Confirmed done: U8 deterministic keys/wire v7, U10 lazy Aeron publications with periodic snapshot
  and heartbeat, U11–U13 service assembly/WS/protocol, U14 health/metrics/shutdown, U15
  engine→service→WS test and `ws_fanout` numbers. Found: `DepthDelta` is emitted only when visible
  depth changes, so event-only entries are absent from the depth stream (the service derives `U`/`u`
  itself); `BarRecord` has no `quote_volume` and the wire is already v7, so adding `q` would be a v8
  break; `BarAgg::new` seeds `last_live_ms` with the trade time and suppresses the first live BAR;
  Aeron publications never close on leadership loss; there is no two-instance payload-parity test;
  and the plan's version/status banner is stale. Queued as #22, #23, #33 and #34, with docs in #21
  and the Linux pinned fan-out run in #18. Working tree only; not committed.

- **2026-12-01 — Historical bars deployed and live-validated (OrbStack, TDengine 3.3.6.13).** Rolled
  `matchengine-marketdata:history-arm64-v17` to four writer services and the read-only global in
  `match-eu-1`. Live checks: `sealed_through = event_watermark - 1500 ms`; btcusdt
  `authoritative_finality=true` with its durable cursor on the last applied fill; the global mirrors
  the same cursor and reports `writer=null`; gbpusd held 104,464 legacy durable gaps, stayed
  `input_incomplete=true`/non-final, `/bars` returned `X-Bar-Open-Gaps` plus synthetic windows, and
  its persisted `last_ord=i32::MAX` remained readable; `/klines`/`/bars` matched TDengine's exact
  18-decimal values; `/bars?since=` returned `seq`/`rev` repair rows. Deleting the TDengine pod
  produced an immediate `503` (no silent empty fallback) and the same query recovered with the
  stored bar. Two live-only defects were fixed: TDengine 3.3 reserves `keep` (now backtick-quoted in
  the retention probe, with a regression test) and legacy `bar_state.first_ts` could sit ahead of
  the stored bars, making pre-restart `/klines` ranges look pre-listing (startup now reconciles and
  persists the earliest stored time). `410`, `REPLICA 3`/VGROUP and non-UTC `INTERVAL` remain
  unverified. Working tree only; not committed.

- **2026-12-01** — Historical correctness and event-time finality implemented. Every TDengine
  TIMESTAMP column now uses one strict decoder (exact microseconds or RFC3339 with a timezone) and
  `bar_gaps.open` requires a JSON boolean. The feed publishes a deterministic event-time watermark
  only for trade/depth/bar/status events; idle heartbeats, reset snapshots and GAP frames cannot
  advance it. The builder seals only from that watermark plus the configured lag, `seal_due` reads
  no clock, and `/klines`/`/bars` derive finality from durable `bar_state` with a lagging floor.
  Late-window identity now re-derives every prior fill and compares all aggregate/provenance fields,
  and every independent blocked window stays protected. Rollup selection uses tri-state range
  probes and returns `503` on query failure; verified KEEP returns `410` for wholly expired ranges
  while pre-listing ranges stay empty; typed DECIMAL/TIMESTAMP/INT validation quarantines a poison
  row and persists valid siblings. `/history/status` and `/ready` expose watermark, lag, blocked
  windows and `authoritative_finality`. A verifier pass then closed four follow-ups: trade-log
  adjacency no longer fabricates gaps (non-trade Raft entries are normal), plain writer lag no
  longer writes durable gaps, only exact sealed-window rewrites close repairable local gaps while
  input-loss ranges stay open, `/history/status` reads durable open gaps even on read-only
  replicas, a benign `Reconnected` signal no longer poisons finality, and tap drops are attributed
  per symbol. Follow-up hardening gives every independent source loss its own durable range, bounds
  the `bar_last_ord` cursor to TDengine `INT` so a blocked `(1,0)` window cannot corrupt
  `bar_state`, and queues a failed REST gap close for retry on the next poll (MDS-I08, partial).
  Market-data 74 lib + 19 history + 18 WebSocket tests, fmt and clippy pass. Working
  tree only; not committed. Live TDengine 3.3.6.13 validation is recorded in the deployment entry
  above.

- **2026-11-30** — Market-data audit blockers remediated. `docs/MARKET_DATA_SYSTEM_AUDIT_2026-11-30.md`
  now keeps MDS-B01–B04, MDS-I18 and MDS-SQL05 in its remediated-history section rather than the
  active findings. The fixes reject zero/unsupported historical intervals, force boundary-checked
  resync after source loss, re-derive late history windows from exact retained fills, and prevent
  durable cursors advancing beyond successful per-interval writes. Writer spools use a bounded 1 Gi
  RWX PVC; operator pruning is scoped to market-data claims so shard PVCs are untouched. Malformed
  or non-2xx TDengine responses no longer acknowledge writes. Market-data, control-plane and Aeron
  tests, fmt and clippy pass. Committed in `eedf9e1`; live TDengine remains unrun and the changes are
  not deployed.

Completed work is summarised here; detailed evidence, measurements and implementation notes remain
in git history and the linked docs. For the full history, check out `TODO.md` from an earlier commit
(`git log -- TODO.md`).

- **2026-11-28** — Production-overlay terminal patch cleanup (`717f1f8`): removed the stale
  `match-terminal` Deployment image patch after the `TradingTerminal` CRD took over rendering.
  The terminal digest now belongs in `TradingTerminal.spec.image`; all three Kustomize builds pass.
- **2026-11-28** — Quorum-loss test flake fixed: the write that verifies recovery was pinned to the
  first elected survivor, which could step down before the write landed and return `NoLeader`. It
  now goes through a member-aware client across nodes 2 and 3. Six full-suite runs (two default, four
  with `MATCHENGINE_TEST_TIMEOUT_SCALE=2`) pass with 106 cluster tests.
- **2026-11-28** — Interrupted-membership test flake fixed: after killing the leader it pinned the
  first agreeing survivor for `add_learner` and the follow-up write, which could step down before
  those calls and return `NoLeader`. Both now go through a member-aware client. Five full-suite runs
  (three default, two with `MATCHENGINE_TEST_TIMEOUT_SCALE=2`) pass with 106 cluster tests.
- **2026-11-28** — `test_partition::restarted_former_leader_with_stale_log_cannot_disrupt_quorum`
  flaked on CI with `NoLeader`: after killing the leader it pinned the first agreeing survivor id,
  which stepped down before the next write burst. The test now waits for a *stable* leader (two
  agreeing samples 500 ms apart), performs post-failover writes through a member-aware client that
  follows the current leader, and re-confirms the leader before capturing the term used by the
  PreVote proof. All final writes also use the member-aware client. Three consecutive CI-setting
  full-suite runs pass (106 cluster tests).
- **2026-11-28** — CI cluster-test flakes fixed. GitHub runners are ~2.5x slower than a dev laptop;
  short fixed deadlines failed on five tests (including the supervisor's `children did not start`).
  Cluster wait deadlines now go through `common::wait_secs`, scaled only in CI by
  `MATCHENGINE_TEST_TIMEOUT_SCALE=2`; sleeps and Raft election/heartbeat timeouts stay fixed. The
  two process-wide test hooks without a target filter (`MATCHENGINE_TEST_LEASE_SKEW_MS` and the
  reversion watcher overrides) gained `_TARGET` HTTP-address filters so parallel tests cannot
  affect each other. The fsync-failure test no longer requires observing a transient 503 (a fast
  recovery legitimately goes straight to ready). Local runs pass with CI settings and with the
  `async-wal` feature; fmt and clippy clean.
- **2026-11-27** — P2 Raft edge cases E13–E20 from `docs/RAFT_EDGE_CASE_TEST_MATRIX.md` implemented,
  closing all 20 cases. `test_quorum.rs` covers five voters losing quorum and a whole-cluster
  no-fsync restart with different tails; `test_determinism.rs` compares identical event tapes across
  failover, snapshot/truncation and a Day close during transfer; `test_transport.rs` injects tonic
  statuses into unary and stream append; `test_client.rs`, `test_membership.rs` and `test_async_wal.rs`
  cover exhausted discovery, read auto-forward, concurrent learners and pending-tail loss. Engine
  suite: 236 lib + 106 cluster tests, plus 3 async-WAL tests, fmt and clippy pass.
- **2026-11-27** — Trading terminal CRD integration (#17) shipped. `TradingTerminal` is the eighth
  `matching.io/v1` CRD, with model/catalog/CRD plumbing, a renderer emitting the nginx Deployment,
  Service, Ingress, PDB, HPA and both NetworkPolicies (inline `DNS_UPSTREAM` resolver, pinned md/desk
  upstreams, `maxUnavailable:0`), operator observe/status/prune wiring, backup/reconcile/CLI support,
  manager create/list/detail/manifests/upgrade endpoints with an image picker, validation, and a
  fourth manager view linking to the WebUI. The browser still reaches order entry only through the
  order-system BFF and market data only through the market-data service — never engine `/write`.
  `deploy/terminal.yaml` is now a legacy fallback and the production overlay no longer includes it.
  Control-plane suite: 245 lib + 7 bin + 8 integration tests, fmt and clippy pass.
- **2026-11-27** — P1 Raft edge cases E06–E12 from `docs/RAFT_EDGE_CASE_TEST_MATRIX.md` implemented.
  `test_min_voters.rs` rejects a live shrink below four voters while writes keep committing;
  `test_leadership.rs` transfers leadership through both the console action and `Raft::trigger()`
  under continuous write-batch load; `test_read_policy.rs` drives the real `ReadIndex` fallback from
  `local_lease` with a debug clock-skew hook; `test_snapshot.rs` covers a follower's pre-install event
  cursor contract and snapshot-stream cancellation with retry; `test_concurrent.rs` proves 800 keyed
  writes across a leader kill produce contiguous unique sequences with no duplicates and identical
  tapes; `test_failure.rs` injects an fsync failure at the commit marker and verifies no false ack
  plus a `/ready` gate until recovery. All hooks are debug-only/inert by default. Engine suite: 236
  lib + 98 cluster tests, fmt and clippy pass. E13–E20 were completed the same day (see above).

- **2026-11-26** — Stop and GTD index refactor (#21) shipped. Parked stops moved from a scanned
  `Vec` to a sequence-keyed `BTreeMap` with a trigger-ordered index and an elected set; election
  keeps admission order via the sequence-ordered elected set, `observe_trade` walks only trailing
  stops, and cancel/amend lookup is by sequence. GTD/Day deadlines moved to expiry-keyed maps
  (`match_engine/src/order_book/indexes.rs`), so purges split off only due entries and no longer
  rescan bids, asks and stops; the legacy purge output order is preserved by sorting the due set.
  Derived indexes are `#[serde(skip)]` and rebuilt after snapshot install; `StateMachineData` and
  snapshot v11 are unchanged. Added five conformance cases (cascade election order, deadline
  advancement past cancelled/parked orders, Day/GTD purge ordering, expiry bookkeeping across
  fills/amends, multi-stop trailing updates) plus a test-only index consistency assertion after
  every randomized operation. Full engine `cargo test`, Clippy and fmt pass. A paired `replay_mix`
  A/B measured ~5x (170 ms → 33.6 ms warm p50); remaining order-book opportunities are in
  `docs/ORDER_BOOK_PERFORMANCE_REVIEW.md`, with measurements in `docs/PERFORMANCE.md`.
- **2026-11-26** — Order-book review findings implemented (measurements in `docs/PERFORMANCE.md`;
  `SymbolConfig` is borrowed instead of cloned on every apply (rest 3.17 → 1.17 allocs/entry and the
  `apply_path --check` ceilings were tightened); `PegIndex` replaces the full-ladder peg discovery
  scan (zero-peg apply 19 µs → ~0.5 µs, 32-peg apply ~16 µs → 4.3 µs) and `peg_target` computes only
  the BBO each peg needs; `observe_trade` reuses a trailing-stop sequence buffer (3.00 → 2.00
  allocs/entry); `depth`/FOK preflight no longer box their iterators. Two informational harness modes
  (`apply_path --peg`, `--trail`) and a peg-index conformance test were added. Full engine tests,
  Clippy, fmt and all three CI bench gates pass. F4b depth aggregates and F6–F8 remain open.
- **2026-11-26** — Apply-path review findings implemented (measurements in `docs/PERFORMANCE.md`;
  Responses are built only when openraft supplies a responder (follower/replay entries now pay no
  sequence string or event copy), batch events are published with one sink call and incremental
  growth, and the market-data frame's event copy happens after the state-machine lock is released.
  `apply_path` rest/cancel/fill/batch-rest allocations fell from 1.17/1.00/2.00/1.19 to
  0.17/0.00/1.00/0.21 per entry and the ceilings were tightened; batch-rest bytes fell from 1,875 to
  1,141 per entry. New `--sink` and `--tap` modes close the sink/tap measurement gaps, and
  `batch_publishes_one_market_frame_per_sub_request` plus
  `configured_symbol_id_mirror_follows_apply_and_restore` pin the frame and symbol-mirror semantics.
  The HTTP leader symbol guard also reads a lock-free mirror instead of taking the state-machine
  lock. Full engine tests and all three CI bench gates pass.
- **2026-11-26** — Apply-path follow-ups: idempotency keys are shared as `Arc<str>` with
  `Arc<SubmissionRecord>` in both dedupe collections (`apply_path --ids` 3.32 → 2.32 allocs/entry),
  and snapshot `to_content()` reserves the order vector once instead of building two temporary
  Vecs. New `apply_path --ids` and `--batch-peg` modes close two more measurement gaps: a
  128-request batch over 32 pegged orders costs 2.21 µs/entry against 0.22 µs/entry without pegs.
  A4 stays open — removing the per-sub-request peg pass changes which response owns the peg events.
- **2026-11-26** — OrbStack validation of the index/apply-path changes. Docker Hub was unreachable
  from the development host, so the engine was cross-compiled for `aarch64-unknown-linux-musl` with
  `cargo zigbuild` and the static binaries were layered onto the cached runtime image
  (`matchengine-raft@sha256:eb561d18…`). The manager upgrade API rolled all four shards
  (`fx-sup-01`, `fx-eu-01`, `fx-eu-02`, `me-btcusdt`) one at a time; every shard returned to Ready
  with 4/4 updated pods and zero restarts. A live smoke test on `fx-sup-01` verified idempotent
  `Place` retry, a 2-request `/write_batch` with continuous ordinals, `/read`, `/events`,
  `/admission/status` and a gap-free market-data feed; terminal and manager still return 200.
  Inside an OrbStack Linux container the cross-compiled test binaries passed 230 lib + 84 cluster
  tests, `replay_mix --check` and `book_replay --check`. `apply_path --check` passes on Linux and
  macOS. A cold-process blank-row allocation flake on Linux CI (1 call / 15 bytes) is now covered
  by a second uncounted warm-up and a fixed 4-call/128-byte harness allowance; the engine rows keep
  their tight ceilings.
- **2026-11-26** — Safe retries for Cancel/Amend and typed leader redirect (#7). `client_request_id`
  on `Cancel` and `Amend` shares the replicated 262,144-record dedupe namespace with
  `Place.client_order_id`, so a retry returns the original sequence and events without a second
  mutation. Follower `/write` and `/write_batch` now return `503` with a typed JSON body carrying
  `leader_id`, `leader_addr` and the forward reason; `MatchEngineClient` follows it through
  `/metrics` discovery, preserving the `NoLeader` contract before initialization. Edge validation
  bounds all three key fields and rejects duplicate keys across a batch. New unit and cluster
  tests cover the keys and the raw follower redirect.
- **2026-11-26** — OrbStack rollout of the request-key/typed-redirect engine and the order desk.
  Engine `matchengine-raft@sha256:b67b54a3…` and order-system `matchengine-order-system:arm64-v7`
  are live; all four shards and the desk are Ready. The roll briefly stalled because the driver
  shell exited mid-loop, rolling several shards at once: one replica per affected Raft group kept a
  WAL behind the leader's commit while the leader's stale replication match index prevented log
  re-replication, so `/ready` (and therefore the operator's one-pod-at-a-time gate) stayed false.
  Recovery used OpenRaft's own snapshot path only: trigger a snapshot on the lagging group's leader
  and the intended next leader, purge both logs to that index, then transfer leadership — the new
  leader's empty progress selects snapshot replication and the lagging node installs it over gRPC.
  No custom snapshot pull was added. Live checks: follower `/write` returns 503 with
  `leader_addr`; a Cancel retried with `client_request_id` returns the same sequence and events.
  Terminal, desk and market-data feed remain healthy with zero gaps.
- **2026-11-26** — Leader-side automatic recovery for a reverted follower log. `src/log_reversion.rs`
  samples each peer's `/console/api/node` log tail every 5 s on the leader; two consecutive samples
  below the leader's replication match index call OpenRaft's one-shot
  `Raft::trigger().allow_next_revert(peer, true)` and a probe heartbeat. OpenRaft then resets that
  peer's progress and repairs it with normal append/snapshot replication — no custom pull endpoint,
  no manual install and no membership change. Opt out with `MATCHENGINE_AUTO_RECOVER_REVERSION=0`.
  Unit tests cover the detection predicate; full engine tests, fmt and clippy pass. Live pod deletion
  and forced restarts on `fx-sup-01` recovered through the normal path without triggering a reset.
- **2026-11-26** — Race hardening for the leader-side reversion watcher. The first version sampled the leader's `matched` before probing peers and compared it to a peer's later view, which is subject to cross-node read skew. It now probes first and re-reads matched, leadership and membership from a single fresh metrics read after the round-trip, re-checks leadership just before the one-shot trigger, and requires two *identical* consecutive observations so a catching-up follower is never treated as reverted. `matched` only moves forward, so a stale leader read is conservative; the action itself is a speculative one-shot hint that OpenRaft consumes only on a real conflict, so a false arm is a no-op and cannot lose data. Four unit tests cover detection and the repeat-count rule; full engine suite, fmt and clippy pass.
- **2026-11-26** — Lab TDengine moved from `emptyDir` to an 8 Gi `local-path` PVC in
  `k8s_control_plane/deploy/tdengine.yaml`. Host disk reached 99%, the node raised DiskPressure and
  evicted the TDengine pod 192 times in 35 s; because its data was on `emptyDir`, every eviction
  wiped `market_bars`, and the already-running market-data services kept logging "Database not
  exist" / "Table does not exist". Recovered by pruning 3.4 GiB of Docker build cache, deleting the
  evicted pods, and restarting each writer so `ensure_schema` recreated the database, 7 super tables
  and 57 per-symbol child tables. The PVC change was verified by deleting the TDengine pod again:
  `bars_1s` stayed at 38 -> 57 (grew, did not reset) and no service logged a missing-table error.
- **2026-11-27** — P0 Raft edge cases from `docs/RAFT_EDGE_CASE_TEST_MATRIX.md` implemented.
  `test_quorum.rs` proves a 3→1 cluster rejects writes and recovers without divergence;
  `test_partition.rs` proves a restarted former leader with a stale log cannot disrupt the healthy
  quorum (PreVote-on-rejoin); `test_log_reversion.rs` drives the `log_reversion::spawn()` watcher end
  to end using test-only env overrides (5 s / 2 samples by default, 50 ms / 1 in the test) and
  verifies only the lagging peer is reset; `test_storage.rs` injects a pure middle WAL frame gap;
  `test_membership.rs` interrupts a membership change and requires convergence to one valid voter
  set. Engine suite: 236 lib + 91 cluster tests, fmt and clippy pass.
- **2026-11-27** — Late-join cluster coverage. `tests/cluster/test_late_join.rs` now reads the
  stopped node's WAL segments directly (`read_wal_file`, extracting `WalRecord::Entry.log_id.index`
  rather than the byte offset) and asserts the index lag against the leader's commit. The new
  `late_started_voter_with_persistent_wal_joins_quorum` case keeps the node in the three-voter
  membership while it is down, restarts the same id on its old snapshot/WAL, verifies its live log
  and applied index close the observed lag, and proves it is a voting quorum member by committing a
  further write with a third voter stopped. Full engine suite (236 lib + 86 cluster), fmt and
  clippy pass.
- **2026-11-27** — Market-data manager controls (#9) completed. New endpoints: `PUT
  /api/v1/market-data-services/{name}` (edit, image/release preserved), `POST .../scale` (replicas
  and HPA bounds), `POST .../rollback` (restores the image/release saved by the last update), and
  read-only `GET,POST .../plan` mirroring the shard preview plan. `MarketDataServiceStatus` now
  records `previousImage`/`previousRelease`, written by every image update and preserved by the
  operator's status reconcile; rollback swaps them so the action is reversible. The GUI adds
  create/edit and scale modals, row edit/scale/rollback buttons and a third "preview plan" tab with
  scenario select. Verified with 229 lib + 9 other control-plane tests, clippy/fmt, inline JS syntax
  check and a local file-backed manager smoke test covering create/edit/scale, plan scenarios,
  upgrade→rollback→rollback and invalid-scale rejection.
- **2026-11-26** — Historical bars P1 completed and validated. `--history-lease-prefix` creates one
  Kubernetes Lease per symbol (`<prefix>-<symbol>`) and gates flushes, `bar_state` writes and REST
  backfill per symbol; `--history-rest-tail` backfills missing closed windows from a Binance-compatible
  `/api/v3/klines` endpoint with a 750 weight/min budget, `Retry-After`/`418` handling, `source=rest`
  rows and open/closed `bar_gaps` brackets, while feed-position jumps record gaps that `/bars`
  surfaces as `X-Bar-Open-Gaps`. Added `history/lease.rs`, `history/rest.rs`, CLI and renderer flags
  (`spec.history.leasePrefix`), a service-account/Role for writer pods, metrics and unit coverage.
  Rolled to OrbStack with fast writers on `matchengine-marketdata:aeron-arm64-v14`, global read-only
  querier on `history-arm64-v9` and operator/manager on `matchengine-k8s-control-plane:operator-v104`
  (superseding the earlier `aeron-arm64-v11`/`history-arm64-v8` foundation roll). The rollout fixed
  three deployment bugs: a service-account token only on writer pods, an unqualified API-server
  egress rule because this CNI evaluates NetworkPolicy after service DNAT, and six fractional digits
  in Lease timestamps for Kubernetes `metav1.Time`. Exit criteria exercised live: pausing `fx-eu-02`
  moved `historical-bars-eurchf` to `me-btcusdt` within one renewal tick and the returned writer
  stayed paused; deleting a `1m` bar and pointing a writer at a mock klines endpoint restored it with
  exact values and `source=2` while closing the gap. The mock and test row were removed; all five
  pods are Ready with zero restarts, eight Leases held, `/md/bars` and `/klines` 200.
- **2026-11-25** — Fan-out and slow-consumer soak shipped: `market_data_system/benches/ws_soak.rs`
  and `scripts/market-data-soak.sh` drive local and deployed phases (steady, churn, snapshot storm,
  slow consumers, reconnect) with per-second service/engine metric sampling. Added queue-depth/peak,
  encode CPU, broadcast-lag and close-reason counters to `/metrics`. The deployed run (32 clients ×
  16 streams, 8 symbols) passed all phases: 0 depth gaps, 0 driver errors, `queue_peak` 444 < 1,024,
  no engine tap drops and no restarts. Design in `docs/MARKET_DATA_SOAK_DESIGN.md`, results in
  `docs/PERFORMANCE.md`.
- **2026-11-25** — Review fix pass and OrbStack rollout: all concrete bugs and performance defects
  from `docs/CODE_REVIEW.md` were fixed and the report reduced to two unresolved documentation/security
  items. Highlights: postcard `StreamEvents` pages with an explicit wire mirror, 1 Hz full-book cache
  in the order system with per-user filtering, binary-search event paging, bounded console-proxy body
  and snapshot streams, zero-interval/overflow guards, terminal event/leverage/closed-bar fixes,
  portable `DNS_UPSTREAM`, single-source bridge ConfigMap, bundle/drill pairing, and TDengine debug/
  monitor/INFO log suppression. All six images were rebuilt and rolled on OrbStack; verification
  passed (`VERIFY_OK`): 4 shards / 8 symbols / 5 market-data services, 43 acceptance-render checks,
  observability checks, market feed across 8 symbols and per-user BFF filtering. All Rust and npm
  components were bumped to `0.0.15`. The global market-data service was switched to a read-only
  history querier (`--history-read-only`) and the per-symbol fast services now own the TDengine bar
  writers, removing duplicate upserts from the terminal-facing replica. All remaining review findings are folded into the single list
  in **Top priorities**.
- **2026-11-24** — Manager packaging and image supply (#2 closed): checked in a Kustomize base
  (`k8s_control_plane/deploy/kustomization.yaml`) with CRDs, RBAC, the scheduled backup path,
  ingress and observability, plus `overlays/lab` (single-node TDengine, NATS, terminal, local
  tags) and `overlays/production` (three-dnode `deploy/tdengine-ha.yaml` with per-dnode PVCs,
  REPLICA 3, PDB and NetworkPolicy, restricted Pod Security and digest-pinned images). The manager
  now has a checked-in Deployment/Service/NetworkPolicy with probes, Pod Security and the `http`
  Service port the Ingress expects. `scripts/install-control-plane.sh` applies either overlay and
  wires the templated backup Secrets; `scripts/publish-images.sh` builds all five images with
  version `0.0.14`, writes `docker save` tarballs for the image-GC failure mode, or pushes to a
  registry and renders the production digest patch. CI validates all three builds. Production
  evidence (real registry, object-storage backup cycle, CSI snapshot drill) remains gated.
- **2026-11-24** — Observability and HPA metrics (Top priorities #3 closed):
  `k8s_control_plane/deploy/metrics-server.yaml` registers `metrics.k8s.io` so the five market-data
  HPAs and the one order-system HPA report CPU and scale (verified by driving the order-system
  Deployment to two replicas at a 1% target and back to the floor at 70%). A small Prometheus
  server scrapes the JSON→text bridge for engine/market-data `/metrics`, the operator's per-pod
  reconcile/rollout counters and seven alert rules; Grafana has a provisioned dashboard and
  Promtail ships container logs to single-node Loki. Screenshots live in
  `docs/grafana-observability.png`, `docs/prometheus-targets.png` and `docs/prometheus-alerts.png`;
  install and verification are in `docs/OBSERVABILITY.md` and `scripts/check-observability.sh`.
  Production HA, Secrets and retention remain in the production gates.
- **2026-11-23** — Terminal history, 5m/30m rollups and replay evidence (Top priorities #18 closed):
  the pure-React terminal seeds 500 bars from TDengine `/md/klines` and was deployed as
  `matchengine-trading-terminal:arm64-v4`. `market_data_system` materialises `5m` bars and rolls
  `30m` from `5m` children with a `1m` fallback, checked field-by-field in unit tests and live via
  `scripts/check-30m-rollup.py` (18/18 traded windows). The open `30m` bar's `x` now comes only
  from the event-time watermark. `scripts/replay-continuous.sh` drove a continuous GBPUSD tape
  through the BFF, and the lab seeder gave each symbol its own price scale. The historical-bar P0
  checklist item is closed here; its remaining phases stay in Top priorities #9 (ranked #8 at the
  time of that entry).

- **2026-11-22** — Market-data lifecycle/topology work: `place_symbol` now attaches a new symbol
  to every non-paused `MarketDataService` in its cell (per-symbol NATS group or shard-scoped
  multicast group), with unit tests for both transports. Migration plans carry a
  `wait-for-market-data-feed` step and the operator blocks cutover completion until every
  declaring service reports the symbol ready. NATS 4222 egress is scoped to the NATS pods in both
  engine and service NetworkPolicies, and market-data Deployments spread across hostname/zone.
  The wildcard subscriber bind means no one-per-group-per-node restriction is needed. Live
  validation on OrbStack: `eurchf` (EUR/CHF, id 8) was created through the manager GUI onto
  supervisor shard `fx-sup-01`, all five cell services picked it up, the fast/global feeds
  reported it ready after the one-shot rollout, and
  `ws://fast-ws-fx-sup-01…/ws/eurchf@bookTicker` delivered a real bookTicker frame from the
  seeded book. The test exposed a latent defect — a NATS service declaring plain `symbols` (one
  implicit group) would have had its existing symbols silently dropped by the attachment — fixed
  by expanding the implicit group into per-symbol groups first (`operator-v87`). Remaining
  production gates: multi-node NATS + credentials/NKey + JetStream, and multi-node Aeron validation.
- **2026-11-21** — Added [zzxscodes/pitlane](https://github.com/zzxscodes/pitlane) (`ece9c8a`,
  MIT, single commit) to `docs/THIRD_PARTY_INVESTIGATION.md` as Part VI. Verified against source:
  the `FanRing` fail-closed single-producer/64-reader ring, `ReplicaLog` (a capped in-memory quorum
  match-index log with host-driven leadership — not consensus), and `PreTradeGuard` (ordered
  first-failure-wins rule pipeline with typed codes and fail-closed cover). Three findings entered
  the actionable queue: test/live mode isolation and one-permission-bit-per-route in the P1 security
  workstream, an edge/gateway pre-trade rule pipeline as P2, and a generated-docs diff guard in the
  P2 docs-sync item. No code was copied; no latency claims were reproduced.
- **2026-11-20** — Stateless order system (solution G): removed user-range enforcement from the
  BFF (`--user-id-min/--user-id-max` and `DemoApp::require_user` are gone) and collapsed the four
  order-system shards into one Deployment/Service/PDB/HPA. The renderer emits a base-host Ingress
  (`orders.<ingress>`) plus per-shard alias Ingresses, all targeting that Service; the operator
  reports one observation, the manager API/GUI link to the base host, and the stale static
  `orders-index` redirect was removed from `web-ingress.yaml`. Clients now use one order-desk URL
  with plain Ingress load balancing; the public gateway is deferred (decision matrix and full A/F
  design in `docs/GATEWAY_ROUTING.md`).
- **2026-11-20** — Bounded gRPC drain on shutdown: the live roll exposed engine pods stuck in
  `Terminating` past the 60 s grace period. Instrumentation traced it to `grpc_task.await` —
  tonic's graceful shutdown waits for every HTTP/2 connection to close, and peer `AppendStream`
  replication connections stay open on a live cluster. `MatchEngineNode::stop_background` now caps
  the drain at 5 s and aborts the server task on expiry (safe: the node is leaving the cluster and
  peers retry against the remaining voters). A four-voter roll-under-load regression test failed
  before the fix and passes after; live on OrbStack each pod now terminates in ~6 s and the whole
  roll completes in ~1 minute with every order served.
- **2026-11-20** — Raft-native leader discovery and failover: `MatchEngineClient::with_members`
  re-discovers the current leader from `GET /metrics` on transport failure (the cached leader is a
  hint, not a pin); `TargetSpec.engineMembers` and the control-plane renderer wire the full member
  set into order-system `targets.json`. Validated live on OrbStack: a hard leader kill recovered
  after the election with no client restart, and 1,480/1,480 orders succeeded through a full
  one-pod-at-a-time rolling upgrade. The same live roll exposed the graceful-shutdown defect now
  tracked as P1 #2. Design, alternatives and results are in `docs/LEADER_ENDPOINT_ROUTING.md`.
- **2026-11-19** — Backup view in the control plane: the scheduled jobs publish the verified
  result to the `match-backup-status` ConfigMap, the manager serves
  `GET /api/v1/backup-status?shard={name}`, and the shard page gained a **backup** tab showing the
  newest bundle id/age/checksum, the signed drill kind/age/signer, the configured age limits and
  the exact stale reasons (`not configured` until a record exists). The upgrade gate's
  `lastBackupAt` now uses the real published bundle timestamp in CRD mode. A live run against
  OrbStack exercised the whole path: the daily Job created/verified/drilled/signed a 32-object
  `fx-eu-01` bundle, uploaded it, pruned and published; the hourly status Job re-downloaded,
  re-verified the signature and republished; a synthetic old timestamp produced the `stale` state
  with human-readable reasons. `scripts/backup-local-lab.sh` wires both CronJobs to a shared PVC
  (rclone local path) for labs without object storage, and `deploy/rbac.yaml` gained the two
  namespaced Roles for the publish/read path.
- **2026-11-19** — Scheduled backups and signed drills: `deploy/backup.yaml` adds a daily
  `match-backup` CronJob that creates and verifies a bundle, runs `restore --drill`, signs the
  result, uploads the bundle and drill through `rclone`, prunes objects older than
  `BACKUP_RETENTION`, and fails when the newest bundle or drill is stale. An hourly
  `match-backup-status` CronJob repeats the freshness check from object storage. `restore --drill
  --attest-key/--attest-out` writes an HMAC-SHA256 `<bundle-id>.drill.json` + `.drill.sig`, and the
  new `backup-status` command verifies the signature, shard/namespace, bundle checksums and age
  limits. `deploy/backup-alerts.yaml` covers failed and stale jobs; the control-plane runtime image
  now includes `rclone`. The CronJob script was exercised against the live `fx-eu-01` CRDs with a
  local rclone sink: it created a 32-object CRD-only bundle, drilled and signed it, and
  `backup-status` verified the catalog and signature. The manifest defaults to `BACKUP_MODE:
  crd-only` because the local lab has no CSI snapshot driver; the CSI volume drill remains blocked.
- **2026-11-18** — Order-system image inventory and demo replay:
  `GET /api/v1/images?orderSystem={name}` scopes the picker to the system's repository and merges
  node-cached, running and catalog images; the GUI uses an upgrade modal instead of
  `window.prompt`, and the same current-image selection applies to the market-data picker.
  `scripts/replay-order-system.py` translates the checked-in replay fixtures into demo tickets and
  drives the BFF, user-ID shard routing, leader forwarding and the engine together (`--dry-run`,
  `--keep-book`). README/RUNBOOK examples use the OrbStack ingress hosts and the screenshots were
  refreshed.
- **2026-11-18** — Market-data symbol lifecycle: stopping a `SymbolDeployment` removes it from
  every `MarketDataService` that declares it (rendered args, ConfigMap and per-symbol status);
  starting it re-adds the symbol and rolls the service, and a service with no active symbols scales
  to zero and drops its HPA.
- **2026-11-18** — New-symbol rollout fix and NATS acceptance: adding a symbol to an existing
  containers-mode shard no longer deadlocks the operator. A new Raft group has no leader or ready
  replica until every pod carries its container, so the rollout now treats a zero-ready/no-leader
  deployment as unformed, continues while its new containers are running, and skips its quorum
  gate until it has something to protect. A crash-looping new container still blocks the roll.
  `eurusd-g1` was re-enabled and rolled onto all four `fx-eu-01` pods; `eurusd` and `gbpusd` are
  both Ready and the shard rollout is complete. The acceptance harness gained a `nats` phase
  (containers+nats passed in 248s) and the acceptance engine image default moved to
  `matchengine-raft:k8s-nats-arm64-v1`.
- **2026-11-18** — Profile N direct NATS market-data transport: the engine has a `NatsSink`
  (`market-data-nats` feature, `--market-data-nats-url`/`--market-data-nats-subject-prefix`/
  `--market-data-nats-stream-base`), `market_data_system` has a `NatsSource` (`--nats-url`,
  repeatable `--nats-subject-prefix`/`--nats-stream-base`), and the control plane renders
  `transport.mode: nats` with a canonical `md.<cell>.<feed-group>` subject shared by every service
  that covers a symbol. Snapshot requests use `<prefix>.snapshot.request`; Core NATS plus reset
  snapshots is the lab contract. `k8s_control_plane/deploy/nats.yaml` runs a single-node NATS Core
  server. The local engine/service NATS round-trip and the OrbStack deployment are validated; TLS,
  auth, multi-node NATS and JetStream retention remain production follow-ups.
- **2026-11-17** — Market-data feed hardening and supervisor child restart: the source requests a
  snapshot at startup and retries until `snapshot_seen`; each symbol owns an embedded media driver
  and restarts its driver/client after an idle period; the supervisor now restarts a child when
  only its `marketData` configuration changes (new integration test). The market-data images v5/v6
  were rolled and reverted: on the single-node lab the fast and global subscribers still flip the
  Aeron image, so the services are back on v4 and the fast `fx-sup-01` row can still show waiting
  until a relay/dual-publish or one-subscriber-per-group placement is implemented. nzdusd was
  re-added to both market-data service specs and uses its own group `239.1.2.69:24032`.
- **2026-11-17** — Market-data WebUI links and gateway reachability: the market-data tables
  now link to `spec.websocket.ingress` (for example
  `http://fast-ws-fx-eu-01.match-eu-1.example/`) instead of `http://127.0.0.1:<port>`, and use
  `ws://`/`wss://` consistently. The front door labels the `ingress-nginx` namespace
  `matching.io/role=gateway` so the rendered market-data and engine NetworkPolicies admit the
  controller, and the demo terminal service keeps `websocket.tlsSecret` empty because the front
  door publishes HTTP only. Manager `operator-v80`.
- **2026-11-17** — Control-plane, engine-console and order-selector domains:
  `k8s_control_plane/deploy/web-ingress.yaml` publishes `console.match-eu-1.example` (manager GUI,
  API and per-pod engine-console proxy), `engine.match-eu-1.example` (stable engine-console origin;
  the root redirects to `console.match-eu-1.example/?view=engine`) and
  `orders.match-eu-1.example` (order-system selector; the root redirects to
  `?view=ordersystem`), while each order shard keeps its `users-<n>.orders.match-eu-1.example`
  WebUI. The GUI accepts `?view=engine|ordersystem|marketdata-terminal|marketdata-fast`, so the
  redirects open the intended view. Manager and operator are on `operator-v79`.
- **2026-11-17** — Repeatable operator acceptance harness:
  `scripts/operator-acceptance.sh` drives `run`/`render`/`cleanup` against the live OrbStack fleet
  and asserts rendered templates, readiness, order write/read, explicit leadership transfer,
  digest-pinned image roll and rollback (one-pod-at-a-time replacements plus manager rollout
  percentages), stop/start PVC and book continuity, supervisor zero-impact add/stop/start PID
  continuity, reserved create/drop, cross-shard migration with a non-overlapping `raftIdOffset` and
  rollback, and brownfield adoption without recreating the StatefulSet, PVCs or pods. `render` also
  checks the order-system Deployments/HPAs (one-replica floor, 70% CPU target, `maxUnavailable: 0`
  one-surge rollout and no Deployment `spec.replicas`). The full eight-phase run passed in 889s on
  `operator-v78`; `cleanup` also removes retained acceptance PVCs after the catalog record is gone.
  The harness found and fixed two rollout defects: terminating pods still counted as healthy, so the
  operator could delete a second voter before the first replacement was ready, and the
  `currentRevision == updateRevision` fast path could skip a rollback after an `OnDelete` template
  change. The operator now serializes deletions on the in-flight pod and its Ready replacement, and
  decides from pod revisions/images rather than the status fast path. The control-plane Dockerfile
  fetches dependencies in a cached layer.

- **2026-11-17** — Local ingress path for the demo hosts: `k8s_control_plane/deploy/ingress-nginx.yaml`
  installs one class-less ingress-nginx controller so the rendered order-system and market-data
  Ingresses get an address, and `scripts/ingress-frontdoor.sh` publishes its ClusterIP on the Mac's
  port 80 through an `nginx:alpine` Docker front door (macOS needs root to bind 80; NodePorts are not
  host-reachable). The four **Demo order desk** links, shard health and market-data hosts now load
  directly; the controller is plaintext demo plumbing, not a production gateway.
- **2026-11-17** — Executable shard backup and restore: `backup` captures a `VolumeGroupSnapshot`
  or per-PVC `VolumeSnapshot`s, writes `catalog.json`/`backup.json`/`SHA256SUMS` plus an optional
  etcd snapshot, verifies by restoring and hashing every file, and `restore --drill` repeats the
  check. `restore --apply-crds` performs dependency-aware selective CRD merge without deleting
  unrelated objects; `--restore-volumes` creates prefixed PVCs and verifies checksums. Adds the
  `match-backup` RBAC and runbook.
- **2026-11-17** — Order-system multi-target/user sharding: one arm64 image, `--targets` JSON for
  every engine/symbol, user-ID ranges, `OrderSystem` CRD/renderer/operator/status, four live
  `users-*` shards in Kubernetes, control-plane **order systems** tab, and verified cross-symbol
  orders plus cross-shard rejection and owner checks.
- **2026-11-17** — Order-system HPA and rolling updates: per-shard `autoscaling/v2` HPA with a
  one-replica floor, Deployment replica count left to the HPA, paused scale-to-zero,
  `POST /api/v1/order-systems/{name}/upgrade` with a GUI **upgrade** action, `maxUnavailable: 0`
  one-surge shard rolls, per-shard links to the order-system WebUI (order entry stays in the order
  system; the manager no longer proxies orders), and an architecture diagram that includes the
  order-system tier.
- **2026-11-17** — Native arm64 engine and market-data images; four fast-only shard services plus
  a global terminal service spanning every shard feed; per-feed-group channels and wildcard
  market-data receiver binds; one **market data** GUI view with **terminal** and **fast** sub-tabs;
  stateless `POST /api/v1/market-data-services/{name}/upgrade` with source-shard wire-version
  validation and `GET /api/v1/images?marketDataService={name}`; 5-30 s Aeron re-subscribe watchdog;
  control-plane `operator-v61`, market-data `aeron-arm64-v4`, all services Ready.
- **2026-11-16** — Cluster image inventory and upgrade picker (`GET /api/v1/images`), read-only
  nodes/pods RBAC, simplified **upgrade** tab and separate read-only **preview plan** tab,
  `checked_div` rollout percentage, control-plane CI/MSRV checks, `operator-v35` deployment, and
  the Apex-Matching-Engine review in `docs/THIRD_PARTY_INVESTIGATION.md`.
- **2026-11-14/15** — CRD-backed manager and Lease-elected operator; `match-eu-1` adopted with
  digest-pinned images; containers/supervisor/reserved shards; bootstrap, symbol config and
  membership; one-pod-at-a-time rollouts with leader transfer and per-child quorum; release and
  capacity gates; PVC retention; cross-shard cutover/rollback; live GUI and operational console.
- **2026-11-09/10** — Schema-v11 order types (market-to-limit, trailing, peg, STP), snapshot v11 and
  wire v7; OpenRaft 0.10.0 stable; benchmark regression gate; public conformance/property suites;
  event-cursor and restart coverage.
- **2026-11-06/08** — Dedicated Raft runtime (`RAFT_CORE_WORKERS`), WAL fsync modes and byte-bounded
  appends, async-WAL prototype, local-lease reads as default, write admission control, transport
  metrics, production-configuration decision record.
- **2026-10-29/11-04** — Exact 18-scale `Fixed` migration end-to-end; segmented WAL and snapshot
  storage; gRPC-only Raft transport with PreVote; replicated event log, client dedupe and market-data
  feed/Aeron egress; fee/asset model and third-party review.
- **Earlier 2026** — Order book and matching lifecycle, conformance and randomized tests, fee and
  asset semantics, benchmark baselines, demos (order system, market-data service, Kubernetes control
  plane) and documentation.

Design decisions held: one 18-decimal `Fixed` scale; one symbol per process; plaintext internal
HTTP/gRPC behind a trusted private network, with gateway TLS/user authentication deferred until a
secured public edge and user management exist; event order by `(log_index, ordinal)` only; no arena
allocator on the apply path.
