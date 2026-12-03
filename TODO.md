# TODO

Last reviewed: 2026-12-03. Working roadmap only; completed detail lives in the History section and
git history — check out an earlier `TODO.md` from git for the full record
(`git log -- TODO.md`, then `git show <commit>:TODO.md`). Measurements remain in
[`docs/PERFORMANCE.md`](./docs/PERFORMANCE.md). See `AGENTS.md` for commands and the current branch
state.

**Current baseline.** The engine runs OpenRaft 0.10.2 with a segmented WAL, snapshot v11, exact
18-scale `Fixed` values, the full v11 order-type set with STP and asset-aware fees, a replicated
event log, local-lease reads, bounded admission and Aeron/NATS market-data egress. One process or
cluster trades one symbol; multi-symbol isolation is deployment-level. The control plane manages
nine `matching.io/v1` CRDs through the API server, with a Lease-elected operator, one-pod-at-a-time
rolls, release/capacity gates, cross-shard migration, scheduled signed backups and a manager GUI
with create/edit/scale/rollback and read-only preview plans for shards, market-data services and the
terminal. Four fast-only market-data services and one global terminal service feed the React
terminal, which the operator renders from a `TradingTerminal` CR.

All 20 Raft edge cases E01–E20 are implemented; the remaining matrix work is acceptance evidence,
not implementation. The market-data audit blockers MDS-B01–B04, MDS-I01/I02/I18 and
MDS-SQL03/05/08/09 were remediated; later 2026-12-01 batches closed the fence/recovery,
historical-provenance/query, feed-identity/supervision and WebSocket-resource findings detailed in
History. Remaining audit findings stay in the active queue. A 4,096-client one-stream exact
fan-out run passed; the 4,096 × 1,024 aggregate is intentionally capped by the 16,384-receiver
budget and remains a #18 capacity item. A 2026-12-01 review of `docs/MARKET_DATA_PLAN.md` against
the code found completeness/evidence gaps: U9's sparse first-fill bars and per-entry depth deltas
shipped (#22, 2026-12-01); multi-instance parity (#23), the Aeron publication lifecycle (#33) and
bar `q`/wire v8 (#34) remain, with the plan's version drift in #21. Authoritative history was
live-validated in the OrbStack lab on TDengine 3.3.6.13 (`history-arm64-v23`): event-time sealing,
durable-gap finality, exact `/klines`/`/bars` values, repair cursors and the `503` outage path pass;
`410`, `REPLICA 3`/VGROUP and non-UTC `INTERVAL` remain unverified.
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
ledger restart. The lab runs engine `k8s-nats-arm64-v10`, ledger `arm64-v25`, BFF `arm64-v29` and
control plane `operator-v121`; all six desk symbols (btcusdt 11, eurusd 12, gbpusd 13, eurgbp 14,
nzdusd 15, eurchf 16) are ledger-enforced on packed/supervisor shards, with the dispatcher
claim/lease, ledger follower reads and engine follower reads/event streams implemented. The
current state machine is still in-memory with full-state snapshots; #43 tracks the durable
storage/partitioning work needed for large user and asset counts. Not yet implemented: a separate
clearing policy service, PostgreSQL
projection/reconciliation, asset registry, scoped authorization, generic batched/streaming RPC,
per-target clearing leases/HPA and the database-failover drill.
Design: `docs/IN_MEMORY_ASSET_MANAGEMENT.md`; code plan: `docs/LEDGER_RAFT_IMPLEMENTATION.md`.
Order-system placement/tuning benchmark: `docs/ORDER_SYSTEM_BENCH.md`.

**Working order.** The queue below is lab-first: data-integrity/correctness, WebSocket
performance/DoS, security depth, then evidence/rollout. Blocked production gates and docs/optional
work are last. `Rank`, `Class` and `Lab` make the order and the OrbStack validation route explicit;
stable IDs are unchanged. Immediate top 10: **#1, #2, #38, #39, #40, #37, #43, #19, #18, #41**.

Priority key: **P0** = known correctness/security defect, do next; **P1** = production safety,
correctness and operability; **P2** = evidence, scale and important non-blocking work; **P3** =
later/optional. `Rank` is the current working order; `Pri` is production severity. A P2 correctness
defect can outrank a P1 production gate that is blocked or already partly validated in the lab.
`Lab` says whether the full item can be reproduced on the single-host OrbStack lab: **yes** =
end-to-end, **partial** = a meaningful subset, **no** = needs a second host, external object
storage/CSI or a blocked benchmark, **n/a** = documentation. Ranking rule: lab-validatable
functional/data-integrity defects first, then WebSocket performance/DoS and security defects, then
rollout/evidence, then production gates that need infrastructure the lab lacks, then docs/optional.
Within a tier: impact, cheap prevention window, effort. Items marked **blocked** are production
gates: they stay in the queue but do not count as progress in this lab.

## Ranked queue (authoritative)

This is the single active queue. IDs are stable for history and tracker references; `Rank` is the
current OrbStack-first work order. #1 remains rank 1 as the only P0 security gate; after it the
order is functional correctness/data integrity, WebSocket performance/DoS, security depth,
evidence/rollout, blocked production gates, then docs/optional. Completed implementation is
retained in History; audit IDs remain in the notes so every active finding stays traceable without
maintaining a second roadmap.

| Rank | ID | Pri | Class | Item | Status | Lab | Notes / sources |
|---:|---:|---|---|---|---|---|---|
| 1 | 1 | P0 | Security | Production authentication, authorization and credential isolation | open | partial | CODE_REVIEW S1–S5/S7/S13/S14; MDS-I09/I21/I25. OIDC or mTLS, per-route permission bits, test/live `409` isolation, console-proxy auth, nonce CSRF, destructive approvals, session-bound `user_id`, Secret-backed TDengine/Grafana/NATS credentials, TLS and route allow-lists. The service is currently internal/plaintext by design; that is not a production security boundary. |
| 2 | 2 | P1 | Functional | Live TDengine 3.3.6.13 acceptance for authoritative history | lab-validated; HA gates open | partial | MDS-I01/I02/SQL03/SQL08/SQL09 and B03/B04 residuals are implemented and live-validated in the OrbStack lab (`history-arm64-v23`): exact DDL, TIMESTAMP/BOOL REST encoding, verified KEEP, DECIMAL validation, sealing and gap finality, `/klines`/`/bars`, repair cursors and `503` on outage. Two live-only defects were fixed: reserved-column quoting for `keep` and `bar_state.first_ts` reconciliation. Still unverified: `410` (lab KEEP is 3650d), duplicate-`NOW` behavior, `REPLICA 3`/VGROUP placement and non-UTC `INTERVAL`. |
| 3 | 38 | P1 | Ops/Data | Ledger PostgreSQL projection, reconciliation and recovery | open | partial | Design §8.4/§14/§15. Projector batch + checkpoint + outbox, schema/migrations, rebuild from journal, lag/backpressure, engine open-order/hold reconciliation, custody checks and backup/restore drill; verify the DB remains a projection, not the authority. |
| 4 | 39 | P1 | Ops | Ledger Raft production hardening and Kubernetes workload | lab-validated; production hardening open | partial | Implementation doc §7/§11/§13. Done: bidirectional `AppendStream`, role-specific replication/heartbeat/snapshot channels, server HTTP/2 windows/keepalive, a bounded gRPC drain on shutdown, `RPCOption`-driven snapshot chunk sizing, leader-aware API redirects (`ForwardToLeader` maps the leader's Raft host to the uniform API port; `LedgerClient` caches the leader), the 3-voter `ledger-ha` StatefulSet (one PVC per voter, PDB `minAvailable: 2`, anti-affinity/topology spread, API/headless Services, ordinal-0-only bootstrap; leader pod recreated on its PVC and a follower deposit replicated to all three) and the 5-voter `ledger-ha5` profile (ports 7200/7201/7202, PDB 3; bootstrapped 5/5 and served a live `transfer-leader` 0→3, then removed to save lab resources). Also done: `--status-addr` `/health`/`/ready`/`/metrics` with HTTP probes instead of a sidecar; admin RPCs `Init`/`AddLearner`/`ChangeMembership`/`TransferLeader` plus `ledger-cli`; the `min_seq` read barrier (follower redirect + leader-aware client); quorum-loss fail-closed and uncommitted-tail log-reversion tests; and an `OnDelete` roll of all three v5 voters with the account preserved; the OrbStack lab now runs 3-voter engine shards and only the 3-voter ledger cell, with `ledger-ha5` removed. The base NetworkPolicy is now lab-CIDR-free; `ledger-ha-lab.yaml` is the OrbStack overlay and the base admits the monitoring namespace to 7102. Added `rolling_restart_keeps_the_cluster_writable` (follower and leader restarts with writes) and `partitioned_leader_steps_down_and_rejoins` (bidirectional leader isolation, follower election, commit, rejoin) to `ledger/tests/cluster.rs`; ledger suite 46 tests. Remaining: HPA on the stateless BFF/clearing/ingestor tiers (the dispatcher can now share work through #37's `ClaimOutbox`; the ingestor stays a singleton per target until a per-target lease exists; the ledger API runs on the voters and the core StatefulSet stays fixed) and DB failover (blocked on the #38 projector); The ledger cell is now managed by the `LedgerService` CRD (`ledger-service.yaml`): the operator renders voters and workers, writes leader/term/seq status and rolls voters one at a time; the manager exposes ledger list/detail/manifests/scale/upgrade and a ledger GUI view, and the static `ledger-ha.yaml` is a bootstrap fallback. The Raft `read_index`/lease read policy stays a throughput design item. |
| 5 | 40 | P1 | Security | Ledger authorization, withdrawals and admin controls | open | partial | Design §16; overlaps #1. Scoped mTLS/auth for submit/settle/read/admin, `user_id` from session, withdrawal holds/approvals/allowlists, dual-control adjustments, hash-chained audit and no direct DB writes. |
| 6 | 37 | P1 | Func/Sec | Order-system and clearing enforcement integration | lab-validated; hardening open | yes | Design §7.5/§8.6/§9.7. Implemented: gRPC `MatchEngineApi` (`Write`/`Read`/`Events`/`EventsStatus`/`NodeStatus`), order BFF uses gRPC engine and optional ledger `PlaceIntent`/bind plus cancel/amend intents (the ledger ingestor applies ordered events), `MATCHENGINE_HTTP_WRITES=0` refuses JSON order mutations, the clearing ingestor is gRPC, a `dispatcher` worker recovers committed intents, a `202` unknown-outcome response plus `GET /demo/api/orders/{intent_id}` status polling keep a durable hold from becoming a retry-with-a-new-key, and a three-voter place/fill/cancel acceptance test spans a leader kill. The 2026-12-02 OrbStack pass ran the active engine shards on `k8s-nats-arm64-v8`, ledger `arm64-v3` and BFF `arm64-v9` with `btcusdt` target 11: exact holds, fills, cancels, balances and cursor, including a ledger restart; no BFF HTTP writes reached the engine. Two defects found and fixed: the BFF gRPC client had tonic's 4 MiB decode limit (eurusd's full-book read is 4.8 MB), and `--start-at-tail` read `/events/status` over HTTP although the shard policy admits only gRPC 22001 (now `MatchEngineApi.EventsStatus`). Remaining (production hardening, not a lab blocker): a durable/replicated claim lease and per-target clearing lease/HPA (the advisory `ClaimOutbox` lease now lets dispatcher replicas share work safely), network identity/mTLS (with #1/#40), live 202-timeout and `Σ user + clearing = 0` probes, and the lab `MATCHENGINE_HTTP_WRITES=0` switch. The ingestor now follows a failed-over leader through `NodeStatus` before retrying a page. The 4.8 MB `orderbook_orders` read is #42. |
| 7 | 43 | P1 | Architecture/Storage | Ledger durable storage and partitioning for large user/asset counts | open | partial | Design: [`docs/LEDGER_SCALING.md`](./docs/LEDGER_SCALING.md). The in-memory `LedgerState`, full-state postcard snapshots and full-state console clones do not scale to millions of accounts or hundreds of assets. Choose (a) a RocksDB-backed state machine under the existing OpenRaft cell or (b) TiKV/TiDB as the system of record with a stateless ledger and cross-Region 2PC; never both consensus layers. Add retention/open-order caps, 20k/periodic snapshots, snapshot clone reduction, console allocation-bounded reads and a 1M-account/hold restart/soak benchmark. The 2026-12-03 512 MiB OOM incident and the 4 GiB lab floor are recorded in the design note. |
| 8 | 19 | P2 | Perf/Func | WebSocket performance and final-update correctness | open | yes | MDS-I13/I16. Delayed latest-value flush, zero-copy framing where supported, snapshot encoding outside the shared lock, `/klines` query coalescing/pipelining and catalog snapshot reuse. |
| 9 | 18 | P2 | Perf/Sec | Capacity, soak and security assurance | open | yes | MDS-I27; `docs/MARKET_DATA_FANOUT_STRESS_2026-11-30.md`; soak P3. Separate load generator, fixed aggregate-delivery sweep, 4,096 × 1,024 tier, large/combined-frame byte budget, real NATS/Aeron ingestion, TLS/auth and multi-host runs. Fix local soak source lifetime/read deadline first; add the Linux pinned `ws_fanout` run left open by U15. |
| 10 | 41 | P2 | Perf | Ledger RPC and apply-path performance | partial | yes | Design §8.4/§11.5; wire bench is 33 B / 17.2 ns encode / 16.5 ns decode versus JSON 98 B / 110.6 ns / 243.2 ns. Remaining: copy-on-write batch overlay (current `SettleBatch`/`ApplyEngineEvents` stage a full state clone), `SubmitBatch` in one Raft entry, custom Bytes/zero-copy codec, buffer pool, dedicated Raft runtime, 1M-account/hold soak, ingest throughput and gRPC e2e p50/p99. |
| 11 | 42 | P1 | Perf/Func | Engine and ledger leader read offload and follower reads | live-validated; measurement pending | yes | Design: [`docs/PERFORMANCE.md`](./docs/PERFORMANCE.md#leader-read-offload-bff-state-reads-and-event-streaming-2026-12-02). The BFF state poll reads `orderbook_orders`/`_stops` (eurusd ~4.8 MB) from the leader every second. Implemented: gRPC `ReadLinearizable` + leader-anchored `GetLinearizer`, `Read.min_applied_index` with JSON serialization outside the state-machine lock, follower `StreamEvents` (leader anchor + local pages), and a BFF read member for periodic state/book reads with a post-write log-index barrier and leader fallback. The same offload policy is implemented on the ledger client (`LedgerReadMode::PreferFollower` plus a `min_seq` watermark on every query; the BFF opts in), with a 3-voter follower-read test. Keep writes/apply, the lease/ReadIndex anchor and the market-data leader gate on the leader. Remaining: measure `/metrics`, `/read-policy/status` and per-pod CPU under a state-poll load and add a dedicated follower-read benchmark row; do not tune further if apply/WAL dominates. |
| 12 | 14 | P1 | Security | Defence in depth | open | yes | MDS-S01 plus remaining console/desk hardening: manager CSP, correlation IDs, `/events` long-poll admission, URL/redirect policy and nonce CSRF where not covered by #1. |
| 13 | 7 | P1 | Security | Supply-chain and namespace hardening | open | partial | MDS-S02; CODE_REVIEW S9/S10/S15. Pin Actions/base images, `contents: read`, advisory/SBOM job, restricted/default-deny namespaces, TDengine policy and namespace-scoped bridge/backup RBAC. |
| 14 | 13 | P1 | Functional | Profile A feed hardening | open | partial | Aeron image-registration race, single-node multi-subscriber behavior, readiness-gated source startup or source generation, and the 5–30 s watchdog without restart loops. |
| 15 | 11 | P1 | Functional | Rollout invariants and acceptance automation | open | yes | Extract the rollout-candidate decision into a pure function, test one terminating pod/replacement-ready/no-skip invariants, then run the nine-phase `scripts/operator-acceptance.sh` in disposable CI or nightly. |
| 16 | 15 | P1 | Ops/Perf | Observability integration | open | yes | Metric emission and generic Prometheus exposure are done. Remaining: Grafana panels/alerts and manager status for queue bytes, encode CPU, close/decode/source-loss/history counters; restore the scaled-zero lab stack first. |
| 17 | 23 | P2 | Functional | Market-data multi-instance parity and `/metrics` runbook (U14) | open | yes | Start two service instances on identical frames and assert identical `trade`/`bookTicker`/`depth`/`kline` payloads; document the metrics/health signals operators use to verify a replica. Closes FP-X1 and the last non-blocked U14 item. Source: `MARKET_DATA_PLAN` U14; 2026-12-01 plan review. |
| 18 | 33 | P2 | Functional | Aeron leadership-scoped publication lifecycle (U10) | open | yes | Publications are created lazily on the first message and never closed on leadership loss, so a deposed leader keeps idle publications. Add a lifecycle hook (or idle close) and an embedded-driver test; real multi-host fabric remains blocked under #10. Source: `MARKET_DATA_PLAN` U10; 2026-12-01 plan review. |
| 19 | 17 | P2 | Functional | Archive importer, reconciler and gap-gated reads | open | yes | `docs/HISTORICAL_BARS.md` P2: checksummed import, source reconciliation, audited revisions and `409` over known holes. |
| 20 | 31 | P2 | Func/Sec | Archive/replay durability and trade-ID bounds | open | yes | MDS-S03/S04. Object/PVC retention and checksums, replay through the assembler, archive fsync/rotation semantics and collision-free public trade IDs. |
| 21 | 20 | P2 | Functional | Stop-the-world incompatible-upgrade drill | open | yes | Automate backup gate, route disable, all-symbol stop, image/release apply, restart, verification and re-enable. |
| 22 | 26 | P2 | Evidence | Raft acceptance evidence and scenario fidelity | open | yes | `docs/RAFT_EDGE_CASE_TEST_MATRIX.md` §6: isolated runs, `--test-threads=4`, ten-repeat P1 runs and recovery p50/p99. Decide whether E02 needs a live partition, E06 a real binary and E20 a process grid. |
| 23 | 24 | P2 | Performance | CRD scale and soak | open | yes | Thousands of symbols/CRs, status churn, API-server/etcd size, informer memory and workqueue latency. |
| 24 | 25 | P2 | Functional | Ordered pre-trade rule pipeline | open | yes | Typed first-failure-wins halt/blacklist/notional/flow/cancel-ratio/STP policy outside the stateless desk and matching core. |
| 25 | 8 | P1 | Func/Perf | Multi-node NATS | lab-ready | partial | 3-pod Core NATS on OrbStack is feasible; the current lab is single-node. Cluster/failover and optional JetStream retention acceptance remain, and production identity/mTLS is handled in #1. |
| 26 | 9 | P1 | Ops | Backup, registry and storage close-out | blocked here | no | Real object-storage cycle, real registry/digest pull and CSI snapshot drill. Local PVC, `docker save`/`load` and signed CRD drill are validated. |
| 27 | 10 | P1 | Evidence | Multi-host fabric and bare-metal evidence | blocked here | no | Second host, Linux four-voter read/write and lease A/B, real clock drift, Aeron multicast, cgroup v2 isolation and pinned bare-metal workflow. E08 forced fallback is implemented; only real multi-host evidence remains. |
| 28 | 12 | P1 | Deferred | Gateway integration | deferred by decision | partial | `docs/GATEWAY_ROUTING.md`: activate only for a secured public edge, a second non-Rust client or automated cutover. Keep keyed retries and typed leader redirects; do not build A/F speculatively. |
| 29 | 21 | P2 | Docs | Documentation synchronization | open | n/a | Reconcile the contradictions identified in the 2026-11-30 review: CRD counts, stateless order-system layout, typed 503/dedupe, TDengine PVC/schema/finality, Prometheus reload, wire v7 and completed soak counters. Also correct `MARKET_DATA_PLAN` status/version drift (header v2, U8 v5, U9 v6→v7, code v7; U10/U14/U15 partials) and add generated-doc diff checks and paired EN/CN updates. |
| 30 | 27 | P3 | Performance | Deferred performance experiments | open | yes | F4b/F6/F7/F8 and A4/B3/B4. Bench first; do not repeat the reverted inline fill buffer, arena allocator, or losing bucket/sorted-vector prototypes without a new measured hypothesis. |
| 31 | 28 | P3 | Docs | GUI, automation, federation and operator runbooks | open | partial | Remaining order-system forms/actions, migration forms, filters/pagination/diffs/SSE, CLI/OpenAPI/admission surface, multi-cell projection and capacity/DR troubleshooting docs. |
| 32 | 29 | P3 | Security | Lab-only hardening | open | yes | Root/iptables removal and ingress-nginx Secret scope; keep out of production overlays. |
| 33 | 30 | P3 | Optional | Engine optional work | open | partial | Wire negotiation, config exposure, benchmarks/callbacks, transport experiments, backpressure, async-WAL productionization, binary/ITCH/compressed payloads and genuinely required product extensions. Aeron Raft transport is not adopted. |
| 34 | 32 | P3 | Optional | Optional Aeron profiles | blocked on benchmark | no | Only if NATS misses the latency target and multi-node CNI/VPC tests pass. |
| 35 | 34 | P3 | Deferred | Bar quote volume and wire v8 (U9 residual) | deferred by decision | yes | `BarRecord` has no `quote_volume`; the service derives kline `q` from trades. The wire is already v7, so adding `q` is a v8 break requiring a coordinated engine/service rollout. Revisit when a native consumer needs `q` or at the next wire break. Source: `MARKET_DATA_PLAN` U9; 2026-12-01 plan review. |

### First OrbStack passes

#1 is the only P0 production gate, but it is the largest item and only partly reproducible in the
lab. The remaining concrete passes start with data integrity; completed #3/#6/#16/#5/#4/#22 work
and the ledger foundation are recorded in History.

1. **#2 schema and acceptance** — shorten `KEEP` to force `410`, set a non-UTC TDengine timezone, run `--tdengine-auto-create=false` against a mismatched schema, and deploy three dnodes if capacity allows `REPLICA 3`/VGROUP.
2. **#1/#14/#7 security** — TLS plus OIDC or mTLS, route permissions, CSP/CSRF/redirect/long-poll probes, and namespace/RBAC/default-deny.
3. **#38–#40 ledger next** — project to PostgreSQL, then harden the ledger Raft workload and authorization; #37's remaining hardening (dispatcher claim/lease, per-target clearing lease/HPA, live 202-timeout/invariant probes, ingestor reconnect) follows #39/#40 because it depends on those HA/identity pieces. #41–#43 cover performance, durable storage and partitioning. The user-range cell (D7) is the scale-out follow-up after one cell's throughput is measured.
4. **#13/#23/#33 feed evidence** — embedded/external Aeron, two service instances on identical frames, and leadership transfer with publication lifecycle.

The `P0`–`P5` phases inside the historical-bar design are implementation phases, not this file's
P0 defect priority; the historical-bar work (#2/#17 active; #3/#16 done in History) is P1/P2 here.

## Caveats and deferral decisions

- **Gateway (#12):** no public gateway is built until TLS/auth and packaging land, a second client
  that cannot use the Rust client appears, or cutover needs automating. The design stays in
  `docs/GATEWAY_ROUTING.md`.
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
  contiguity and sparse first-fill bars are done (#22, 2026-12-01); multi-instance parity and the
  `/metrics` runbook are #23; Aeron publication lifecycle is #33; bar `q`/wire v8 is deferred in
  #34 because the service derives kline `q` itself; the Linux pinned fan-out run left open by U15
  is in #18. The feed still has no bar timer, so a quiet market publishes no kline until a fill.
- **History writer rollout (#3):** live on `operator-v108`: all four writable history services run
  `history-arm64-v24` as one `Recreate` replica with an HPA capped at one and a bound 1 Gi
  `ReadWriteOnce` spool PVC; btcusdt wrote a spool file, rejected a higher fence, restarted, and
  replayed the post-cursor fill. Remaining: PVC quota/eviction behavior and a true two-writer
  split-brain drill.
- **Ledger lab (#37):** `k8s_control_plane/deploy/ledger-ha.yaml` is the three-voter lab cell
  outside the CRD renderer, pointed at the dedicated `me-btcusdt-leader` Service with
  `--start-at-tail`; the OrbStack lab also applies `ledger-ha-lab.yaml` for node/pod access. The
  former single-voter demo has been removed. `fx-eu-02` is Reserved, so the `audusd`/`usdjpy` order-system targets return
  `503` until that shard is started. The lab does not set `MATCHENGINE_HTTP_WRITES=0` yet, although
  the BFF was verified to use gRPC only. The ingestor follows leader Service pod restarts, but a
  bare leadership change can pin its channel; reconnect-on-`failed_precondition` is part of #37's
  remaining hardening. The v23 roll exposed one startup edge: an ingestor whose first
  `EventsStatus` call hits a refused engine gRPC port exits instead of retrying (target 11 exited
  once and k8s restarted it), so the initial status fetch should back off. The outbox dispatcher
  also still needs the BFF's rejected-event check: a `Rejected` event with `error: None` must
  reject a submit/amend rather than bind or confirm it.

## History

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
  Clarified `docs/IN_MEMORY_ASSET_MANAGEMENT.md` §5.4.1/§6.2/§11.5 and
  `docs/LEDGER_RAFT_IMPLEMENTATION.md`: the v1 ledger stays one Raft cell; the scale-out key is a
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
HTTP/gRPC with TLS and authentication at the gateway; event order by `(log_index, ordinal)` only;
no arena allocator on the apply path.
