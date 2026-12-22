# Order-system BFF stateless HPA plan

- **Date:** 2026-12-18
- **Scope:** `order_system/`, `k8s_control_plane/src/{render,validate,operator,model}.rs`,
  `k8s_control_plane/deploy/quickstart/`, and related docs.
- **Status (2026-12-18):** Implemented Phases 0, 1.1–1.4 and 2.1–2.3; automated tests and local CI
  checks pass. Rolled to the OrbStack `match-quickstart` namespace and live-tested: drain,
  shared limits/listen keys/revocation, PDB, HPA 2→3 scale-up and 3→2 scale-down, HPA/PDB status
  and manager API/GUI all exercised. The live rollout found and fixed two store/socket bugs
  (`user:7` NATS key and close-reason loss when a watch sender drops); see the live evidence below.
  The live baseline in §2 is the pre-change snapshot.
- **Related:** [`LEDGER_USER_SHARDING_DESIGN.md`](./LEDGER_USER_SHARDING_DESIGN.md) §3.6 and §6.11
  (stateless BFF, private sockets, drain, O19/O20), [`GATEWAY_ROUTING.md`](./GATEWAY_ROUTING.md),
  [`order_system/README.md`](../order_system/README.md), [`API_REFERENCE.md`](./API_REFERENCE.md).

## 1. Goal

Keep the order-system BFF a truly stateless compute tier so its Deployment/HPA can scale and roll
without losing durable state, breaking a user's session, or multiplying per-user limits. Durable
orders, intents, outbox records, leases, positions and settlement remain in the ledgers; the
dispatcher, ingestors, routers and workers remain separate processes.

The plan has three priorities:

1. **Make scale-down and rollout safe now** — PDB, readiness drain, WebSocket drain, preStop and a
   shared listen-key store that fails closed.
2. **Remove per-pod correctness dependencies** — cross-pod revocation, shared rate limits and
   socket-cap accounting, and no reliance on process-local client-order-id maps.
3. **Make HPA behavior observable and efficient** — HPA/PDB status in the control plane, drain and
   shared-store metrics, measured CPU/fan-out tuning, and optional custom metrics.

Non-goals: sticky sessions, per-user BFF ownership, moving dispatcher/ingestor/ledger state into the
BFF, implementing the public gateway (#12), user-facing authentication (#1b/#37g), or a shared
replay ring unless measurements require it (O19).

## 2. Live baseline (2026-12-18, `match-quickstart`)

| Item | Observed |
|---|---|
| HPA | `quick-orders` → `Deployment/quick-orders`, min `1`, max `3`, CPU target `70%` |
| Current state | `2` replicas, ~`39%` average CPU (`36m`/`42m` of `100m` request), `desiredReplicas=2`, last scale `02:02:08Z` |
| Behavior | scale up `100%/30s`, 30s stabilization; scale down `50%/60s`, 300s stabilization |
| Conditions | `AbleToScale=True`, `ScalingActive=True`, `ScalingLimited=False` |
| Deployment | `maxSurge: 1`, `maxUnavailable: 0`, requests `100m/96Mi`, limits `500m/256Mi`, `terminationGracePeriodSeconds: 20`, no `lifecycle.preStop` |
| PDB | `minAvailable: 0` (`minReplicas - 1`), currently allows both replicas to be disrupted |
| Listen keys | Both pods use NATS JetStream KV bucket `quickstart-options-listenkeys` |
| Catalog | Both pods loaded `148` targets at catalog revision `47` |
| Traffic | `order_private_sockets 0` at sample time; admitted requests `100,888` / `24,908`; no shedding |

Why two replicas at 39% CPU: HPA computes `ceil(currentReplicas × utilization / target)`. With two
replicas, `ceil(2 × 39 / 70) = 2`; the average must stay at or below `35%` through the 300s scale-down
window before it recommends one. This is a tuning/measurement issue, not a correctness failure.

## 3. Statelessness audit

### Already stateless or safely ephemeral

- Orders, intents, outbox records, leases, positions, balances and settlement are ledger-side;
  `POST /api/v1/orders` and the perp/options equivalents return a durable `202` and status URL.
- The target catalog is ConfigMap/JSON; dynamic options targets reload on a content hash and reject
  a reverted `catalogRevision`.
- Read caches (`/api/v1/state`, full book, perp user state, `trade_fills`, target phase, options
  contracts) are bounded per-pod caches with TTL/version/sequence guards; pod loss only causes a
  read-through.
- `EventHub` watchers start on demand and the engine's retained event window is shared; options
  reconnect falls back to `RESYNC` + `SNAPSHOT` when its local replay ring cannot serve a cursor.
- `OptionsPrivateState` already supports `close_all`, and the shared listen-key NATS backend exists.

### Gaps

| Area | Finding | Risk under HPA / multi-replica |
|---|---|---|
| Listen-key fallback | `ListenKeyStore` silently falls back to process-local keys when NATS is unavailable; with a backend configured, a failed KV operation can fall back to `local_create`/`local_validate`. | A key created on pod A is rejected on pod B; multi-replica correctness is broken. |
| Cross-pod revocation | Options sockets subscribe to `<bucket>.revoked`; spot/perp `DeskKeyRegistry` only receives local `on_revoke` hooks. | Deleting a listen key on pod A does not immediately close desk sockets on pod B (they wait for the 60s expiry check). |
| REST rate limiter | `rate_limit.rs` uses a process-local `OnceLock<HashMap>`; each replica has independent 2,400 weight/min and order counters. | Effective per-user limits multiply by replica count; response headers differ by pod; restart resets counters. |
| Private socket limiter | `PrivateSocketLimiter` is per replica (`8,192` total / `16` per user). | Per-user caps multiply across pods; the global cap is pods × 8,192 (per-pod ceiling is acceptable, aggregate per-user is not). |
| Drain | Actix default signal handling is used; no draining flag, `/ready` stays `200`, no `preStop`, default Actix shutdown timeout is 30s while pod grace is 20s. Private hubs are not explicitly closed with a reconnectable code. | Scale-down/rollout can drop sockets and in-flight requests abruptly; the process may be SIGKILLed before graceful shutdown finishes. |
| PDB | `order_system_pdb` renders `minAvailable: minReplicas - 1` (`0` for min 1). | A node drain can evict every BFF replica. |
| Per-pod fan-out | Each replica runs one options ledger feed task; each replica can open per-target event watchers and asset polls. | Upstream load and idle CPU grow with replicas; observed idle is `36–42m` per pod. |
| Local client-order-id map | `OptionsApiState.client_ids` (`ClientOrderIds`) is populated on the pod that handled placement; ledger `OrderView.client_order_id` already carries the durable id. | A query/order projection on another pod can lose the id if the ledger fallback is missed; the map is unnecessary per-pod state. |
| Control-plane visibility | `OrderSystemStatus` only reports replicas/ready; no HPA current/desired/utilization/conditions, PDB state, listen-key backend or draining pods. | Operators cannot distinguish HPA tuning, a blocked disruption, a local-fallback pod, or a drain in progress. |

## 4. Invariants and decisions

- Any ready replica serves any user, target and request; no session affinity or per-user pod
  ownership.
- The ledger is the durable authority. The BFF never owns an intent, outbox lease, balance or
  position.
- In multi-replica mode, shared listen keys are mandatory. A configured shared backend must fail
  closed (typed `503`) rather than mint/validate a local key; local keys are allowed only for an
  explicitly single-replica/dev deployment.
- Drain closes private sockets with `1012` (service restart/drain) and lets clients reconnect with
  jitter/backoff. `1013` remains reserved for slow consumers; `1000` + `listenKeyExpired` remains
  reserved for listen-key deletion.
- Per-user limits are aggregate invariants across replicas; per-pod global ceilings remain as a
  safety valve. If a shared limiter is degraded, keep a local safety cap and expose a metric/alert
  rather than silently claiming the shared limit is enforced.
- HPA CPU remains the primary scaling signal. Add a custom metric only if measurements show CPU is a
  poor proxy for request/socket load.
- Pending intents survive any BFF pod loss because dispatcher/ingestor/worker leases are
  ledger-side; never add BFF-owned recovery state.

## 5. Implementation phases

### Phase 0 — HPA/PDB and drain hardening (P0, do first)

#### 0.1 PDB: one disruption at a time

- Change `k8s_control_plane/src/render.rs::order_system_pdb` from
  `minAvailable: minReplicas - 1` to `maxUnavailable: 1`.
  - With one replica this still allows the single pod to be drained (unlike `minAvailable: 1`,
    which would block node drain).
  - With two or more replicas it prevents two BFF pods from being disrupted at once and tracks HPA
    scale changes naturally.
- Add render tests for `minReplicas: 1` and `minReplicas: 2+`, and assert the PDB selector still
  matches the Deployment pods.
- Update `docs/LEDGER_USER_SHARDING_DESIGN.md` §3.6 (currently documents `minAvailable =
  minReplicas - 1`) and any control-plane docs/tests that assert the old field.

#### 0.2 Pod drain contract

`order_system/src/health.rs`:

- Add an `AtomicBool` `draining` to `HealthState` with `begin_drain()` / `is_draining()`.
- `/ready` returns `503` with `{"ready":false,"draining":true}` while draining; `/health` remains
  `200` so liveness does not restart a draining pod.
- Keep probe reads atomic-only; the dedicated health thread must not touch the API runtime.

`order_system/src/main.rs` + middleware:

- Disable Actix's default signal handling (`.disable_signals()`), install one explicit lifecycle
  path using `matchengine_service::shutdown_signal()`.
- Before stopping the server: set draining, reject new non-probe requests with retryable
  `503`/`Retry-After` (a draining envelope, e.g. `code: -1001, kind: "draining"`), and close all
  private WebSockets with `1012`/`"server draining; reconnect"`.
  - `/health`, `/ready` and `/metrics` stay exempt from the rejection middleware.
  - Add `close_all` support for the desk sockets (`DeskKeyRegistry`, `EventHub`, `AssetHub` as
    needed) and call the existing `OptionsPrivateState`/`OptionsWsHub::close_all`. Do not emit
    `listenKeyExpired` for a drain; it is only for revocation.
- Call `ServerHandle::stop(true)` and await the server future with an explicit
  `shutdown_timeout` (for example 15s) below the pod grace period. Stop/cancel the options feed and
  watcher background tasks on shutdown so tests and local runs exit cleanly. (Implemented as
  `--shutdown-timeout-ms`, default 15000, plus a short `--drain-delay-ms` default 1000 window so
  `/ready` flips and retryable `503` responses reach clients/proxies before Actix stops accepting.)
- Keep `--health-addr` working for local runs and tests.

`k8s_control_plane/src/render.rs::order_system_deployment`:

- Add `lifecycle.preStop` sleep (`5s`) so endpoint removal propagates before SIGTERM, and raise
  `terminationGracePeriodSeconds` from `20` to `30` (5s preStop + up to 15s server drain + margin).
- Keep rolling `maxSurge: 1`, `maxUnavailable: 0`; keep probes on the dedicated health port.

Metrics:

- `order_draining` gauge (`0`/`1`), `order_private_socket_drain_total` counter (or per-hub drained
  count), and `order_http_rejected_draining_total`.

Tests:

- Unit tests for `HealthState` draining and the rejection middleware (probes exempt, non-probe
  `503`).
- An integration test that spawns the binary with `--health-addr` and a temporary target file,
  opens an HTTP request and/or a private socket, sends SIGTERM, and asserts: `/ready` becomes
  `503`, new non-probe requests get retryable `503`, the socket receives `1012`, and the process
  exits `0` within the configured drain timeout.
- Render tests for preStop, grace period, probes and PDB.

#### 0.3 Shared listen keys: required and fail-closed

Runtime:

- Add an explicit flag/env, e.g. `--require-shared-listen-keys` /
  `ORDER_REQUIRE_SHARED_LISTEN_KEYS=1`. When set, startup fails if NATS is not configured or the
  KV bucket cannot be opened; the pod never starts ready with local keys.
- Refactor `ListenKeyStore` so a configured NATS backend never falls back to `local_create`,
  `local_validate`, `local_extend` or `local_delete` on a failed KV operation. Return a typed
  error and map it to `503`/`Retry-After` (e.g. `listen_key_store_unavailable`) without creating a
  key.
- Keep the process-local map only when no NATS backend is configured and shared keys are not
  required (single-replica/dev).
- Expose `order_listen_key_backend{backend="nats"|"local"} 1` and
  `order_listen_key_errors_total`; consider a readiness reason if the shared backend becomes
  unusable.
- Move the `<bucket>.revoked` NATS subscription into `ListenKeyStore` (one subscriber per process)
  and invoke all registered revocation hooks. This closes both options sockets (`OptionsWsHub`) and
  desk sockets (`DeskKeyRegistry`) on every pod; remove the options-only subscription from
  `OptionsPrivateState::start`.
- Ensure key expiry still closes sockets on all pods via the existing periodic validation path,
  and that revocation is idempotent for the publishing pod.

Control plane:

- In `k8s_control_plane/src/validate.rs::validate_order_systems`, require non-empty `natsUrl` and
  `optionsListenKeyBucket` whenever the effective `maxReplicas() > 1` (including the derived max
  from `spec.replicas`). Report a typed validation error rather than relying on a runtime fallback.
- In `render.rs`, pass `--require-shared-listen-keys` whenever `max_replicas() > 1`. Quickstart
  already sets both NATS fields; keep single-replica dev allowed.
- Add validation and render tests for single-replica-local and multi-replica-required cases.

Tests:

- Unit tests for a configured backend failing closed (mock/injected failing KV operation) and for
  one revocation hook firing both desk and options registries.
- Live two-pod OrbStack test: create a key on pod A, validate/connect on pod B, delete on pod A and
  observe sockets on pod B close immediately; stop NATS and verify no pod mints a local key.

### Phase 1 — Multi-replica correctness and limits (P1)

#### 1.1 Shared rate limiting

- Extract a small `RateLimitStore` abstraction from `order_system/src/rate_limit.rs`; keep the
  process-local store as the default for single-replica/dev and tests.
- Add a shared NATS JetStream KV implementation for multi-replica mode (for example bucket
  derived from the listen-key bucket or a new `--rate-limit-bucket`, configurable in the CRD later).
  Store per-identity `KeyWindow` state with the existing fixed windows, CAS updates and TTLs, so
  weight/order counters and `X-MBX-USED-WEIGHT-1M` / order-count headers are consistent across
  pods.
- If the shared store is unavailable, fall back to a local safety cap, count
  `order_rate_limit_degraded_total` and alert; do not fail open without any limit. Document the
  degraded semantics.
- Wire `--nats-url`/the shared store into `RateLimiter::shared_default()` construction in `main.rs`
  and render the required args for multi-replica systems.
- Tests: store contract tests for both implementations (window rollover, 429/418, headers), plus a
  two-process test proving a user's combined requests hit one limit.

#### 1.2 Private socket cap accounting

- Keep the per-pod global ceiling (`--private-ws-max-connections`) as a safety valve.
- Enforce the per-user ceiling (`--private-ws-max-connections-per-user`) across replicas using a
  shared NATS KV lease/counter keyed by user, renewed while a socket is open and released on close
  (TTL handles crashed pods). If the shared store is unavailable, keep the per-pod cap and expose a
  degraded metric.
- Add `order_private_socket_shared_cap_degraded_total` and document whether the cap is aggregate or
  per-replica in `/metrics` and the README.
- Tests: two-process per-user limit; stale lease expiry after a killed pod; normal release on
  disconnect.

#### 1.3 Remove per-pod client-order-id dependency

- Confirm every `/eapi/v1` order projection path prefers `OrderView.client_order_id` (the ledger's
  durable field) and remove the `ClientOrderIds` fallback map once tests prove parity; if any legacy
  path still needs it, keep it only as a documented best-effort fallback and cover cross-pod
  placement/query/cancel by `clientOrderId`.
- Add a test that places an order on process A and queries/cancels/projects it on process B,
  including `clientOrderId`, pending status and terminal status.
- Audit the demo-only `leverages` map and confirm no ledger-mode risk or correctness path reads it.

#### 1.4 Two-process integration coverage

Add a test harness (or OrbStack script where a real NATS server is required) covering:

- placement on A, status/state read on B, and cancel/amend on B;
- private reconnect landing on the other pod (desk backfill/resync; options `RESYNC` +
  `SNAPSHOT`);
- killing A while an intent is pending: the ledger dispatcher still completes it, and B returns the
  terminal result;
- shared listen keys/revocation and shared rate/socket limits from §0.3–§1.2.

### Phase 2 — HPA observability, tuning and fan-out (P2)

#### 2.1 Control-plane HPA/PDB status

- Extend `OrderSystemStatus` (`k8s_control_plane/src/model.rs`) with an additive HPA/PDB summary,
  for example:
  - HPA: `minReplicas`, `maxReplicas`, `currentReplicas`, `desiredReplicas`,
    `currentCpuUtilization`, `targetCpuUtilization`, `conditions`, `lastScaleTime`;
  - PDB: `maxUnavailable`/`minAvailable`, `currentHealthy`, `desiredHealthy`,
    `allowedDisruptions`;
  - shared-store/readiness summary (listen-key backend, draining pods if exposed).
- Populate it in `operator.rs::observe_order_systems` by reading the HPA and PDB through the
  Kubernetes API; tolerate 404s and older clusters without failing the OrderSystem status write.
- Update the CRD status schema (`deploy/crds.yaml`), manager API/detail and GUI order-systems view;
  add operator/render/model tests and update docs.
- This is an additive status-only change; do not change the wire or storage versions.

#### 2.2 Metrics, alerts and HPA tuning

- Add metrics for drain, listen-key backend/errors, rate-limit backend/degraded counters and shared
  socket-cap degradation; include them in the control-plane Prometheus bridge/alert rules.
- Publish an HPA sizing note and benchmark:
  - observed idle is ~`36–42m` per pod with a `100m` request, so two idle replicas sit above the
    `35%` scale-down threshold at a `70%` target;
  - measure idle and peak CPU after Phase 2.3 removes avoidable per-replica work;
  - choose `resources.requests.cpu`/target so idle is below the scale-down threshold and peak load
    still scales out before saturation; recommend `minReplicas: 2` for production disruption
    resilience and `minReplicas: 1` for quickstart.
- Keep CPU as the primary HPA metric. If load tests show CPU is a poor proxy for I/O-bound request
  or socket load, add an optional Prometheus-adapter custom metric (in-flight requests or RPS) and
  document the extra dependency rather than replacing CPU by default.

#### 2.3 Measure and reduce per-replica fan-out

- Measure per-pod CPU and upstream calls at 1/2/3 replicas: options ledger feed, `EventHub`
  watchers, `AssetHub` pollers and health probes.
- Start the options ledger feed lazily when the first options private socket exists (or share one
  feed via NATS fan-out if measurements justify O19); avoid per-pod polling for idle targets.
- Keep correctness independent of any fan-out optimization: any pod must still serve any user with
  a fresh `SNAPSHOT`/`RESYNC` fallback.

### Implementation notes (2026-12-18)

- **Phase 0:** PDB `maxUnavailable: 1`; `/ready` 503 draining while `/health` 200; retryable
  `503 draining` envelope; private sockets closed `1012` / `"server draining; reconnect"`; renderer
  `preStop` 5 s, grace 30 s and `--require-shared-listen-keys` for `maxReplicas() > 1`; NATS
  listen-key store fails closed with typed 503 `listen_key_store_unavailable` and a unified
  `<bucket>.revoked` subscriber; `order_system/tests/drain.rs` covers the SIGTERM contract.
- **Phase 1.1:** `SharedKv` facade (`order_system/src/shared_kv.rs`, NATS JetStream KV +
  `MemoryKv` test implementation) backs `SharedRateStore` in NATS bucket
  `<optionsListenKeyBucket>-ratelimit` (120 s max age, CAS, hashed identity keys); failure falls
  back to the per-replica safety cap and increments `order_rate_limit_degraded_total`; metrics
  `order_rate_limit_backend{backend="nats"|"local"}` and `order_rate_limit_degraded_total`.
  `nats_shared_limiters_aggregate_two_pods` (`#[ignore]`, requires `NATS_URL`) is the manual NATS
  acceptance for rate and socket limits.
- **Phase 1.2:** shared per-user private-socket cap via `<optionsListenKeyBucket>-sockets`
  (per-pod count lease, 30 s TTL renewed every 10 s, released asynchronously on drop, stale leases
  pruned on CAS); the per-replica global ceiling remains. All four private WS handlers await
  `PrivateSocketLimiter::acquire`; degraded fallback keeps the local per-user cap and increments
  `order_private_socket_shared_cap_degraded_total`; metrics
  `order_private_socket_shared_cap_backend{backend="nats"|"local"}`.
- **Phase 1.3:** process-local `ClientOrderIds`/`OptionsApiState.client_ids` removed; options
  projection/cancel reads ledger-durable `OrderView.client_order_id`; tests cover fresh-instance
  query/retry and the spot ledger test covers placement on A, query/retry/cancel on B and
  terminal projection on A plus pending status on B. `DemoApp.leverages` is documented as
  display-only metadata (no ledger risk/correctness path reads it).
- **Phase 1.4:** in-process two-`DemoApp` coverage exercises cross-pod placement/status/query/
  cancel/amend, delayed dispatcher bind and pending states; NATS-gated manual test covers shared
  listen-key/rate/socket aggregation. A live multi-pod OrbStack drill remains in §6.
- **Phase 2.1:** `OrderSystem.status.hpa` and `status.pdb` are additive; `observe_order_systems`
  reads `autoscaling/v2` HPA and `policy/v1` PDB tolerating 404s, maps conditions/replicas/CPU/
  disruption counts and summaries, and tests decode both specs. The manager GUI shows observed
  HPA replicas/CPU/last-scale, PDB allowed disruptions/health and warning rows for
  `AbleToScale`/`ScalingActive` false, `ScalingLimited` true and PDB `DisruptionAllowed` false.
  The PDB sets `unhealthyPodEvictionPolicy: AlwaysAllow` so an unhealthy/terminating BFF pod
  cannot block a node drain, and validation rejects a provided resources block without a positive
  `requests.cpu` (HPA CPU utilization would otherwise report `ScalingActive=False`).
- **Phase 2.2:** rendered order-system pods carry `prometheus.io/scrape`/`port`/`path` and
  `deploy/prometheus/prometheus.yaml` adds the `match-order-system` pod job plus alerts
  `OrderSystemDrainStuck`, `OrderSystemSharedStoreDegraded`, `OrderSystemListenKeyLocalBackend`
  and `OrderSystemRequestShedding`; sizing note is in `docs/KUBERNETES_CONTROL_PLANE.md` §9.5.
- **Phase 2.3:** the options ledger feed starts lazily on the first admitted options private
  socket (`ensure_feed_started`); an idle replica holds no feed task. `EventHub` watchers and
  `AssetHub` pollers already start on demand. Live idle CPU dropped from the pre-change
  `63–67m` per pod to `16–24m` after the lazy feed roll; HPA target utilization at 2–3 idle
  replicas is `18–23%` of the 100m request (below the `35%` scale-down threshold for two replicas).

### Live OrbStack evidence (2026-12-18, `match-quickstart`)

Rolled `matchengine-order-system` and `matchengine-k8s-control-plane` (local tag `0.0.41-hpa3`
after the fixes below) with `quick-orders` at `minReplicas=1`, `maxReplicas=3`, CPU target `70%`,
requests `100m/96Mi`, limits `500m/256Mi`:

- **Operator/render:** Deployment gained `--require-shared-listen-keys`, `preStop` `sleep 5`,
  `terminationGracePeriodSeconds: 30` and Prometheus scrape annotations; the PDB became
  `maxUnavailable: 1` with `unhealthyPodEvictionPolicy: AlwaysAllow` and
  `disruptionsAllowed: 1` at two replicas. `OrderSystem.status.hpa`/`status.pdb` populated with
  current/desired replicas, CPU %, conditions, `lastScaleTime`, disruption counts and summaries;
  the manager API (`GET /api/v1/order-systems/quick-orders`) and order-systems GUI served the new
  fields and warning logic.
- **HPA:** idle CPU was `16–24m` per pod (`18–23%` of request); under 16-client
  `GET /api/v1/backends` load, 41,079 requests completed with 0 errors, per-pod CPU hit
  `~400m` (capped by the 500m limit), and the HPA scaled `2 → 3` in ~45s; after load stopped it
  scrolled down `3 → 2` (`lastScaleTime` advanced) and continued the stabilization/scale-down
  path toward the configured floor. The 500m CPU limit caps per-pod burst throughput; production
  should size requests/limits and `minReplicas: 2` per the sizing note.
- **Drain:** killing PID 1 with SIGTERM flipped `/ready` to `503 {"ready":false,"draining":true}`
  while `/health` stayed `200`; a new `/api/v1/backends` request got `503` with
  `kind: "draining"` and `Retry-After: 1`; a desk private WebSocket closed with `1012`/
  `"server draining; reconnect"`; the container terminated with exit code `0`.
- **Shared limits and listen keys:** a shared rate identity charged weight `10` on pod A and then
  `20` on pod B; 16 desk sockets across A/B hit the shared per-user cap (17th got `429` on both
  pods) and a released slot was reacquired on the other pod; an options listen key created on A
  was kept alive and validated on B, and deleting it on A closed sockets on B with
  `listenKeyExpired` + `1000`/`"listen key deleted"` (options and desk sockets, ~2 ms).
- **Bugs fixed during the live pass:** (1) the shared listen-key per-user index used `user:{id}`,
  which contains a colon forbidden in NATS JetStream KV keys; shared key creation failed closed
  with `503 listen_key_store_unavailable` (previously the error was swallowed and fell back to
  local keys on one pod). It is now `user-{id}` with key-format and NATS round-trip tests.
  (2) When the socket hub removed a connection it dropped the frame/watch senders; the socket
  task's `frames.recv() -> None` branch broke before reading the watch close reason, emitting an
  empty close frame instead of `1000`/`1012`/`1013`. All four private-socket loops now preserve
  the watch close reason when the frame channel closes, with a regression test.

## 6. Verification and rollout

### Automated checks

Run the normal repository CI matrix for touched crates, including:

- `order_system`: `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test` (with `--locked` where CI uses it);
- `k8s_control_plane`: fmt, clippy, `cargo test --locked` and kustomize render checks for
  `deploy/`, `deploy/quickstart/`, and overlays;
- `scripts/check-docs.py`, `scripts/check-pins.py`, `git diff --check`;
- MSRV (`rustup run 1.95.0 cargo check ... --all-targets --locked`) for `order_system` and
  `k8s_control_plane`;
- no terminal or ledger changes unless a response/error contract changes; if it does, run the
  affected crate/terminal checks as well.

### Live OrbStack acceptance

Run on `match-quickstart` after building and rolling the images:

1. HPA scales `1 → 2 → 3` under sustained load and back down within the configured windows; no
   durable intent is lost or duplicated.
2. PDB reports the expected allowed disruptions; deleting/draining one pod leaves another ready and
   serving.
3. SIGTERM drain: `/ready` returns `503` while draining, new requests receive retryable `503`,
   private sockets receive `1012` and reconnect to another pod, and the process exits `0` within
   the grace period.
4. Delete a listen key on pod A and observe matching sockets on pod B close immediately.
5. Stop NATS in multi-replica mode and verify the BFF does not silently create local keys; startup
   with `--require-shared-listen-keys` fails closed when the bucket is unavailable.
6. Cross-pod rate limit and per-user socket cap checks match the documented aggregate limits.
7. Manager/API/GUI show HPA current/desired/utilization/conditions, PDB status and shared-store
   health.

### Rollout order

1. Land and test the Phase 0 BFF binary first (drain hooks and shared-store fail-closed behavior),
   then update the control-plane renderer/validator so new flags/preStop/PDB are rendered. If the
   renderer adds `--require-shared-listen-keys` before the BFF image understands it, the new pods
   will fail startup; roll the BFF image before enabling that flag (or roll them together).
2. Roll `quick-orders` and verify `/ready`, drain, PDB and shared listen-key behavior.
3. Land Phase 1 with its two-process/NATS coverage and verify on OrbStack before changing HPA
   tuning.
4. Land Phase 2 status/metrics and tuning after baseline measurements; keep changes additive and
   reversible.

## 7. File map

| Area | Files |
|---|---|
| Health/drain | `order_system/src/health.rs`, `order_system/src/main.rs`, `order_system/src/load_shed.rs`, `order_system/src/metrics.rs`, `order_system/src/private_limits.rs`, `order_system/src/event_hub.rs`, `order_system/src/private_assets.rs`, `order_system/src/user_data.rs`, `order_system/src/options_private.rs` |
| Shared keys/revocation | `order_system/src/options_private.rs` (`ListenKeyStore`), `order_system/src/user_data.rs` (`DeskKeyRegistry`), `order_system/src/main.rs` |
| Rate/socket limits | `order_system/src/rate_limit.rs`, `order_system/src/private_limits.rs`, `order_system/src/main.rs` |
| Client order id | `order_system/src/options_api.rs` (`ClientOrderIds`), `order_system/src/eapi.rs` |
| Control plane | `k8s_control_plane/src/render.rs`, `k8s_control_plane/src/validate.rs`, `k8s_control_plane/src/operator.rs`, `k8s_control_plane/src/model.rs`, `k8s_control_plane/deploy/crds.yaml`, `k8s_control_plane/deploy/quickstart/platform.yaml` |
| Docs | `order_system/README.md`, `docs/LEDGER_USER_SHARDING_DESIGN.md`, `docs/KUBERNETES_CONTROL_PLANE.md`, `docs/API_REFERENCE.md`, this file |

## 8. Open decisions and recommended defaults

| Decision | Recommended default |
|---|---|
| Shared rate-limit/socket accounting (O20) | NATS KV shared backend in multi-replica mode now; migrate enforcement to the public gateway when #12 lands. Keep local safety caps and degraded metrics. |
| Shared replay ring / options fan-out (O19) | Defer; correctness never depends on it. Implement only if replica CPU/upstream load measurements justify it. |
| HPA metric | CPU primary; optional custom RPS/in-flight metric via Prometheus adapter only after load tests show CPU is a poor proxy. |
| Production replica floor | `minReplicas: 2` for disruption resilience; quickstart `minReplicas: 1`. PDB `maxUnavailable: 1`. |
| Shared listen-key outage behavior | Fail closed (`503`/not ready); never fall back to local keys when multi-replica shared keys are required. |
| Private socket close codes | `1012` for drain/restart, `1013` for slow consumer, `1000` + `listenKeyExpired` for key revocation/expiry. |
