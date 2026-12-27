# OrbStack lab observability

The reference lab now has a complete metrics/logging plane. It separates two
concerns deliberately:

- **HPA CPU metrics come from `metrics-server`** (`metrics.k8s.io/v1beta1`).
  All five market-data HPAs and the one order-system HPA immediately report
  `cpu: N%/70%` and scale between their configured floor and ceiling (the quickstart order BFF
  allows up to three replicas with a `100m` CPU request so a burst can shed across replicas).
- **Prometheus, Grafana and Loki are the evidence plane.** They scrape metrics,
  evaluate alerts and ship container logs; they are not on the HPA control
  path, so a Prometheus restart cannot freeze autoscaling.

Everything is lab-scale: one replica per component, 7-day retention, emptyDir
storage, plaintext hosts under `*.match-eu-1.example` and admin/admin Grafana.
Production needs Secret-backed credentials, TLS, three-dnode HA and real
retention/object storage; see §11 of
[`docs/KUBERNETES_CONTROL_PLANE.md`](./KUBERNETES_CONTROL_PLANE.md).

## Install

```shell
kubectl apply -f k8s_control_plane/deploy/metrics-server.yaml
kubectl apply -f k8s_control_plane/deploy/prometheus/bridge.yaml
kubectl apply -f k8s_control_plane/deploy/prometheus/prometheus.yaml
kubectl apply -f k8s_control_plane/deploy/prometheus/grafana.yaml
kubectl apply -f k8s_control_plane/deploy/prometheus/loki.yaml
```

Promtail copies only a small allowlist of pod labels (`app`, instance, cell, cluster, role, shard,
environment) plus `namespace`/`pod`/`container`; copying every pod label exceeds Loki's default 15
label-name limit on engine pods. Loki's lab `limits_config` also raises `ingestion_rate_mb` to 32 and
`ingestion_burst_size_mb` to 64 because the continuous replay and health/metrics probes generate
bursts above the 4 MB/s default. Both are lab-only settings in `deploy/prometheus/loki.yaml`.

The operator must be built from this revision so it serves its `/metrics`
endpoint, and `k8s_control_plane/deploy/operator.yaml` adds the
`match-operator-metrics` Service (port 9091):

```shell
docker build --platform linux/arm64 -f k8s_control_plane/Dockerfile \
  -t matchengine-k8s-control-plane:operator-v97 k8s_control_plane
kubectl apply -f k8s_control_plane/deploy/operator.yaml
kubectl -n match-control set image deployment/match-operator \
  operator=matchengine-k8s-control-plane:operator-v97
```

Prometheus does not watch its ConfigMaps: after editing `prometheus-config` or
`prometheus-rules`, call `POST /-/reload` (the Deployment sets
`--web.enable-lifecycle`):

```shell
kubectl -n match-observability exec deploy/prometheus -- \
  wget -qO- --post-data='' http://127.0.0.1:9090/-/reload
```

## Verify

`./scripts/check-observability.sh` runs the checks below and exits non-zero on
failure. The individual commands are:

```shell
kubectl get apiservice v1beta1.metrics.k8s.io          # AVAILABLE=True
kubectl get hpa -n match-eu-1                           # CPU/<70%>, not <unknown>
kubectl -n match-observability get pods                 # bridge, prometheus, grafana, loki, promtail
kubectl -n match-eu-1 get deploy orders -o jsonpath='{.status.replicas}'
```

Prometheus UI: <http://prometheus.match-eu-1.example/> (`/targets` shows
`json-bridge`, both `match-operator` replicas — scraped by pod so counters do
not jump between leader and standby — and `prometheus`, all `up`; `/alerts`
shows seven rules). Grafana: <http://grafana.match-eu-1.example/> (`admin`/`admin`), with a
provisioned **MatchEngine · Lab Observability** dashboard and both datasources.
Loki is queried through Grafana or the API; container logs from
`match-eu-1`, `match-control` and `match-observability` arrive with `namespace`,
`pod`, `container` and rendered `matching.io/*` labels. Promtail's own `/targets`
and `/service-discovery` pages are at <http://promtail.match-eu-1.example/>.
All four UIs are served by the checked-in Ingress and the port-80 front door — no
`kubectl port-forward` is needed.

A real scale test: set the `OrderSystem` CR's `spec.autoscaling.targetCpuUtilization`
to `1` (patch the CR, not the HPA — the operator re-renders the HPA every 10 s),
watch the Deployment reach two replicas, then restore `70`. Scale-down follows
the renderer's 300 s stabilisation window.

## Screenshots

![Grafana lab observability dashboard](./grafana-observability.png)

![Prometheus target health](./prometheus-targets.png)

![Prometheus alert rules](./prometheus-alerts.png)

## Component details

### metrics-server

`deploy/metrics-server.yaml` runs one replica with `--kubelet-insecure-tls`
(OrbStack's kubelet serves a certificate that does not match its InternalIP).
Besides the usual pod/node read RBAC it needs `nodes/stats`, `nodes/metrics`
and `pods/metrics` `get` for the kubelet's SubjectAccessReview, the built-in
`extension-apiserver-authentication-reader` Role and the `system:auth-delegator`
ClusterRole. Without those the APIService registers but scrapes return `403`.

### JSON → Prometheus bridge

`deploy/prometheus/json_bridge.py` is mounted from a ConfigMap into a
`python:3.12-alpine` pod. It discovers the rendered `*-metrics` Services
(one port per engine slot) and `*-marketdata` Services through the Kubernetes
API, fetches their JSON, unwraps the engine's `{"Ok": {...}}` envelope,
flattens nested objects (raft fields, `data_metrics`, `server_metrics`,
`transport_metrics`) into numeric samples and serves one text exposition on
`:9090`. Labels are `cell`, `shard`, `slot`, `pod` for engines and `cell`,
`service`, `pod` for market data. A 5-second cache bounds the load on the
engine HTTP ports. String fields become `_info` metrics so `state` can be
graphed without pretending it is numeric.

The bridge also discovers any Service labeled
`app.kubernetes.io/name: match-options-pricer`, flattens its JSON `/metrics`
under `options_pricer_*` (healthy/ready/degraded, source errors, snapshot age)
and feeds `OptionsPricerDegraded`, `OptionsPricerNotReady` and
`OptionsPricerSourceErrors`. With the quickstart index feed, each source fetch
runs on a bounded daemon worker and both underlying providers (Yahoo and CNBC)
are queried concurrently, so a slow DNS resolver or half-open HTTP connection
cannot freeze the polling loop; fetch failures are logged rate-limited and
recoveries are logged.

Series are named `matchengine_*`, `marketdata_*` and `options_pricer_*`. The bridge emits
`matchengine_has_leader` separately from `matchengine_current_leader`: node IDs
are 0-based, so leader `0` is valid and `current_leader == 0` cannot mean
"leaderless". Declared metrics ports for empty/reserved slots (no endpoint, or
connection refused) are skipped rather than reported as failures; real scrape
errors emit `bridge_scrape_failed{target="..."} 1`, and a failed Kubernetes
discovery emits `bridge_scrape_failed{target="discovery"} 1`. No engine image
rebuild or per-pod sidecar is needed.

### Operator metrics

`match_operator` exposes `/metrics` on `--metrics-port` (default 9091) with
dependency-free atomics:

| Series | Meaning |
|---|---|
| `match_operator_reconciles_total` | successful reconcile passes |
| `match_operator_reconcile_failures_total` | passes returning an error |
| `match_operator_reconcile_duration_ms{,_max}` | lifetime average / slowest pass |
| `match_operator_reconcile_duration_ms_sum` | duration sum; `rate()` gives a rolling average for `OperatorSlowReconcile` |
| `match_operator_applied_objects_total`, `..._pruned_objects_total` | applied/pruned objects |
| `match_operator_status_writes_total` | CRD status writes |
| `match_operator_rollouts_total` | pod rollout actions |
| `match_operator_action_failures_total` | failed individual actions |
| `match_operator_leader` | 1 while this replica holds the Lease |

The operator pod template carries `prometheus.io/scrape=true`,
`prometheus.io/port=9091` and `prometheus.io/path=/metrics`; Prometheus uses pod
discovery in `match-control` so each replica is a stable target. A single
Service-DNS target would load-balance scrapes between leader and standby and
make the counters appear to jump.

### Ledger scrape

The `LedgerService` renderer adds `prometheus.io/scrape=true`,
`prometheus.io/port=<statusPort>` and `prometheus.io/path=/metrics` to every voter pod. The
`match-ledger` Prometheus job discovers pods labelled `app.kubernetes.io/name=match-ledger` and
scrapes the status listener directly (text exposition, no JSON bridge). Metrics include
`ledger_targets_close_only`, `ledger_outbox_pending`, `ledger_outbox_quarantined`,
`ledger_outbox_oldest_lag_seqs`, `ledger_outbox_leases`, `ledger_seq` and the Raft counters.
Scraping all three voters is intentional: each exposes the same replicated state and a per-pod
label makes a stale member visible.

The spot `LedgerService` renderer also gives each per-target ingestor `--status-addr
0.0.0.0:<apiPort+3>` (7103 in the lab), the same `prometheus.io/scrape` annotations and an
observability ingress rule to that port. Ingestor metrics are process-local (`ledger_ingest_*`):
pages/events/applied/skipped/failures, `unknown_sequence` and `amend_pending` retries/grace
expirations, close-only publishes/failures/active latch, stalled/stall-ms/grace-remaining,
stall warnings/suppressed/recoveries, standby lease polls, cursor/engine-tail/lag (`tail
log_index - cursor log_index`), `has_more` and `lease_held`. Repeated `ledger ingest stalled`
warnings are rate-limited per error class to `--stall-log-interval-ms` (default 30 s) and report
the suppressed count; short bind-race retries are metric-only.

### Ledger integrity probe

`deploy/ledger-probe.yaml` runs a synthetic probe in `match-observability` (included by the lab
overlay). Every 60 s it places a tiny far-from-market `eurusd` buy through the order BFF with
`wait_ms: 0`, the immediate ledger-only 202 handoff, polls the durable intent until it is
open, cancels it, then reads `ledger-ha-console:7102/console/api/ledger` and sums every user and internal
(external/clearing) row per asset. It exposes:

- `ledger_probe_handoff_ok` — 1 when the 202 + status URL + bind/cancel cycle succeeded;
- `ledger_probe_zero_sum_ok` and `ledger_probe_asset_imbalance{asset="<id>"}` — the double-entry
  invariant;
- `ledger_probe_last_run_timestamp_seconds`, `ledger_probe_runs_total`,
  `ledger_probe_errors_total` and `ledger_probe_handoff_latency_ms`.

The `ledger-probe` Prometheus job scrapes it; `LedgerProbeDown` (2 m), `LedgerHandoffProbeFailed` (5 m),
`LedgerClearingImbalance` (1 m) and `LedgerProbeStale` (5 m) alert on failures. `/live` is always
200 so a failing probe is not restarted in a loop; `/health` turns 503 until both checks pass.

### Perp-ledger scrape

The `PerpLedgerService` renderer adds the same scrape annotations to every perp voter, using
`statusPort = apiPort + 2` (7202 in the lab). The `match-perp-ledger` Prometheus job discovers pods
labelled `app.kubernetes.io/name=match-perp-ledger` and scrapes the read-only status listener.
Metrics include `perp_raft_has_leader`, `perp_raft_last_applied`, `perp_state_seq`,
`perp_positions`, `perp_pending_outbox`, `perp_outbox_leases`, `perp_liquidations`,
`perp_bridge_pending`, `perp_submit_*`, `perp_await_pending_*` and `perp_wait_orders_*`
(`waits`/`ready`/`timeouts`/`wakeups`). Per-cell read budgets export
`perp_read_budget_requests_limit`, `perp_read_budget_units_limit`,
`perp_read_budget_units_per_sec`, `perp_read_budget_inflight_reads`, `perp_read_budget_peak_reads`,
`perp_read_budget_inflight_units`, `perp_read_budget_peak_units`,
`perp_read_budget_window_units`, `perp_read_budget_admitted` and `perp_read_budget_rejected`;
`PerpLedgerReadBudgetSaturated` alerts on sustained rejects. The same listener backs the HTTP
startup/readiness/liveness probes: `/ready` is 503 without a known leader or applied state machine.
All perp binaries drain on SIGTERM, so a voter roll does not wait out the 30 s grace period.

### Options-ledger scrape

The `OptionLedgerService` renderer adds the same scrape annotations to every option-ledger voter,
using `statusPort = apiPort + 2` (7402 in the QQQ reference cell). The `match-options-ledger`
Prometheus job discovers pods labelled `app.kubernetes.io/name=match-options-ledger` and scrapes
the read-only status listener. Metrics include `options_raft_has_leader`,
`options_raft_last_applied`, `options_state_seq`, `options_contracts`,
`options_positions` (open positions only), `options_pending_outbox`, `options_outbox_leases`, `options_bridge_pending`,
`options_liquidations`, `options_contracts_trading`, `options_contracts_close_only`,
`options_contracts_expired`, `options_contracts_settled`, `options_submit_*`,
`options_await_pending_*` and `options_wait_orders_*`. `/ready` is 503 without a known leader or an applied state machine, and
every options binary drains on SIGTERM.

### Order BFF probes and shedding

Every rendered order-system Deployment carries a dedicated health container port (`spec.port + 1`,
also exposed as a Service `health` port) and starts the BFF with `--health-addr 0.0.0.0:<port+1>`
and `--workers 2..8` derived from the CPU limit. The dedicated listener runs on its own OS thread
and answers `/health` and `/ready` from atomics, so kubelet probes are isolated from the Actix API
workers, the event/asset push hubs, the dynamic options-target reloader and the background
per-target ledger phase refresher. Probes use `startupProbe /health` (2 s period/timeout, 30
failures), `readinessProbe /ready` (3 s period, 2 s timeout, 3 failures) and `livenessProbe
/health` (10 s period, 3 s timeout, 6 failures). The main listener's `GET /ready` is O(1), and
non-probe requests above `--max-inflight-requests` (default 1024) get a retryable
`503 overloaded` envelope with `Retry-After: 1`; the order-system pods are scraped directly by the
`match-order-system` Prometheus job (`prometheus.io/scrape=true`, port `spec.port`, path
`/metrics`). `/metrics` exposes `order_http_inflight_requests`, `order_http_peak_inflight_requests`,
`order_http_admitted_requests_total`, `order_http_shed_requests_total`, `order_health_ready`,
`order_draining`, `order_http_rejected_draining_total`, `order_private_socket_drain_total`,
`order_listen_key_backend{backend="nats"|"local"}`, `order_listen_key_errors_total`,
`order_rate_limit_backend{backend="nats"|"local"}`, `order_rate_limit_degraded_total`,
`order_private_socket_shared_cap_backend{backend="nats"|"local"}` and
`order_private_socket_shared_cap_degraded_total` for diagnosis. `scripts/order-system-soak.py`
opens many private sockets across the target catalog while probing both listeners; see
`order_system/README.md`.

### Alerts and dashboard

`prometheus-rules` ConfigMap defines `BridgeScrapeFailed`, `MarketDataGap`,
`MarketDataSymbolNotReady`, `MarketDataDiscoveryQuarantined`, `MarketDataFeedQuarantined`,
`OperatorLeaderless`, `OperatorReconcileFailures`,
`OperatorSlowReconcile`, `EngineLeaderMissing`, `LedgerNoLeader`, `LedgerTargetCloseOnly`,
`LedgerOutboxQuarantined`, `LedgerOutboxLag`, `LedgerHandoffProbeFailed`,
`LedgerClearingImbalance`, `LedgerProbeStale`, `PerpLedgerNoLeader`,
`PerpLedgerOutboxBacklog`, `OptionsLedgerNoLeader`, `OptionsLedgerOutboxBacklog`,
`OptionsLedgerBridgeBacklog`, `OptionsContractCloseOnly`, `OptionsContractUnsettled`,
`OrderSystemDrainStuck`, `OrderSystemSharedStoreDegraded`, `OrderSystemListenKeyLocalBackend` and
`OrderSystemRequestShedding`.
`MarketDataDiscoveryQuarantined` fires on `marketdata_discovery_quarantined > 0` (a registration
that failed validation or a retryable feed/dependency start and may still be retrying) and
`MarketDataFeedQuarantined` on `marketdata_discovery_feed_quarantined > 0` (a live feed that
latched a sticky semantic identity violation); the same counters are exposed in
`/discovery/status`, `/ready` and the manager live-symbols view.
`LedgerTargetCloseOnly` aggregates across voters so a replicated close-only gate produces one alert,
not one per replica. `OrderSystemDrainStuck` alerts on a BFF pod that has stayed draining for over
2m; `OrderSystemSharedStoreDegraded` fires when shared rate-limit, per-user socket-cap or
listen-key KV operations fall back/fail; `OrderSystemListenKeyLocalBackend` flags a multi-replica
BFF still using process-local listen keys; `OrderSystemRequestShedding` fires when the BFF sheds
in-flight admission. HPA health itself has no Prometheus rule here: `metrics-server` does not
expose HPA status as Prometheus samples in this lab, so the operator records the rendered HPA/PDB
observation in `OrderSystem.status.hpa`/`status.pdb` and the manager GUI/API shows it (alongside
`kubectl get hpa`).

The provisioned Grafana dashboard covers leader counts, bridge scrape
failures, gap rate, Raft last-log index, market-data message rate, operator
reconcile/rollout rate and reconcile duration, plus perp-ledger leader/
readiness, pending outbox, positions, bridge pending, submit rate and state
progress.

### Log shipping

Single-node Loki (filesystem, 7-day retention) plus a Promtail DaemonSet
reading container logs. Promtail 3.4 adds a `spec.nodeName=<HOSTNAME>` selector
to pod discovery, so `HOSTNAME` is set from `spec.nodeName` through the
downward API; otherwise it discovers zero targets. Docker-backed nodes expose
`/var/log/pods/.../0.log` as a symlink that Promtail will not follow, so the
relabel rule builds the path from `__meta_kubernetes_pod_container_id` to
`/var/lib/docker/containers/<id>/*-json.log`.
