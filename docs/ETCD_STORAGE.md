# etcd storage used by the Kubernetes control plane

This note describes the etcd keyspace used by the `k8s_control_plane` reference
deployment and the per-product registration objects. It is a logical map of what the
Kubernetes API server persists; the manager, operator, market-data service, ledgers, workers
and terminal never open an etcd client.

**Status:** current for the sixteen desired-state catalog CRDs, the operator-written
`LiveContract` read model, the auxiliary `MarketDataRegistration` CRD and the built-in
workloads (2026-12-22). The billboard design and B1 details are in
[`CONTRACT_BILLBOARD.md`](./CONTRACT_BILLBOARD.md).

---

## 1. Scope and rules

The control plane has one source of truth for desired state:

- the sixteen desired-state `matching.io/v1` catalog custom resources stored by the Kubernetes
  API server in etcd;
- one operator-written `LiveContract` read-model CR per spot, perpetual, option and delivery
  contract;
- the auxiliary `MarketDataRegistration` CR used by dynamic market-data discovery;
- Kubernetes built-in objects (`Deployment`, `StatefulSet`, `Service`, `ConfigMap`, `PDB`,
  `NetworkPolicy`, `Pod`, `PVC`, `Lease`, RBAC) that the manager, operator and kubelet use;
- no application database for desired state in the live deployment.

**Never:**

- connect to etcd directly from the manager, operator, gateway, engine, ledger, market-data
  service, worker or terminal;
- put engine WAL, snapshots, order books, match events, balances/positions, market data or
  archives in CRs, ConfigMaps or etcd;
- treat an etcd snapshot as an engine/ledger backup. It backs up Kubernetes state, not the
  order books, balances or WAL stored on the PVCs and in the product ledgers.

The paths below use Kubernetes' default etcd prefix `/registry`. A cluster can change the prefix
with `--etcd-prefix`, and the API server may encode values as protobuf rather than JSON. Treat these
paths as an operational map, not a stable API.

The desired-state inputs are still **federated**: each product has its own catalog objects. The
operator projects them into one `LiveContract` read model per contract (B1/**#53a**, landed
2026-12-12); spot/perp feed registration, group/chain revision and settlement gates remain
B2–B5. See [`CONTRACT_BILLBOARD.md`](./CONTRACT_BILLBOARD.md).

## 2. CRD definitions

The catalog CRDs are cluster-scoped definitions stored at
`/registry/apiextensions.k8s.io/customresourcedefinitions/<plural>.matching.io`:

| Kind | Plural | Primary use |
|---|---|---|
| `Cell` | `cells` | Cell identity, capacity, storage/gateway policy |
| `SymbolShard` | `symbolshards` | Engine Raft group/placement and pod template |
| `TradingSymbol` | `tradingsymbols` | Immutable spot/perp symbol or option contract engine symbol |
| `SymbolDeployment` | `symboldeployments` | One generation's slot/port/engine placement |
| `SymbolRoute` | `symbolroutes` | Gateway route and shadow/rollback references |
| `MarketDataService` | `marketdataservices` | Feed/WS service, transport and static feed groups |
| `OrderSystem` | `ordersystems` | BFF targets, user shards and autoscaling |
| `LedgerService` | `ledgerservices` | Spot ledger cell and workers |
| `PerpLedgerService` | `perp-ledgerservices` | Perp ledger cell, markets and workers |
| `DeliveryLedgerService` | `delivery-ledgerservices` | Delivery-futures ledger cell, contracts and worker supervisor |
| `OptionUnderlying` | `optionunderlyings` | Option underlying/reference metadata |
| `OptionExpiry` | `optionexpiries` | Option expiry calendar/phase |
| `OptionSeries` | `optionseries` | Option contract terms and engine target |
| `OptionsRiskPolicy` | `optionsriskpolicies` | Per-underlying margin/leverage policy |
| `OptionLedgerService` | `option-ledgerservices` | Options ledger cell and contract bootstrap |
| `TradingTerminal` | `tradingterminals` | Terminal deployment/ingress/upstreams |
| `LiveContract` | `livecontracts` | Operator-written read model: terms, engine, feed, ledger, grouping, phase, revision |

The auxiliary discovery CRD is:

| Kind | Plural | Primary use |
|---|---|---|
| `MarketDataRegistration` | `marketdataregistrations` | One live contract/feed registration, read by market data |

All catalog kinds are `matching.io/v1` and namespaced. Their status is exposed through the
`/status` subresource. Kubernetes stores the status **inside the same object value** as the spec;
`/status` is an API subresource, not a second etcd key. `MarketDataRegistration` has a status
subresource, but the data-plane read path does not write it today; market data reports readiness
through `/discovery/status` and `/ready`, and a status write-back is a follow-up.

`MarketDataRegistration` is written by the operator (the options family supervisor), not by the
market-data service. The service has read-only `get`/`list`/`watch` permission; the current
discovery loop re-lists every `--discovery-k8s-poll-ms` (default 2 s) and leaves a long-lived
watch cache for a later phase.

## 3. Desired-state keys

For a namespaced CR the key is:

```text
/registry/<group>/<plural>/<namespace>/<name>
```

The live `match-eu-1` catalog currently contains keys such as:

```text
/registry/matching.io/cells/match-eu-1/eu-1
/registry/matching.io/symbolshards/match-eu-1/me-qqq-options
/registry/matching.io/tradingsymbols/match-eu-1/qqq-options
/registry/matching.io/symboldeployments/match-eu-1/qqq-options-g1
/registry/matching.io/symbolroutes/match-eu-1/qqq-options
/registry/matching.io/marketdataservices/match-eu-1/qqq-options-marketdata
/registry/matching.io/optionunderlyings/match-eu-1/qqq
/registry/matching.io/optionexpiries/match-eu-1/qqq-261225
/registry/matching.io/optionseries/match-eu-1/qqq-261225-500-c
/registry/matching.io/optionsriskpolicies/match-eu-1/qqq-policy
/registry/matching.io/option-ledgerservices/match-eu-1/options-qqq
/registry/matching.io/ordersystems/match-eu-1/orders
/registry/matching.io/ledgerservices/match-eu-1/ledger-ha
/registry/matching.io/perp-ledgerservices/match-eu-1/perp-btcusdt
/registry/matching.io/tradingterminals/match-eu-1/terminal-eu
/registry/matching.io/marketdataregistrations/match-eu-1/options-qqq-1
```

Braces and lists are shorthand; each expanded name is a separate etcd key. Counts and exact
names change with the cell; query the API server rather than hard-coding them.

Product registration map:

| Product | Terms / identity | Placement and routing | Ledger / collateral | Feed registration |
|---|---|---|---|---|
| Spot | `TradingSymbol` | `SymbolShard` + `SymbolDeployment` + `SymbolRoute` | `LedgerService` + `OrderSystem.ledgerAddr` | one `MarketDataRegistration` per active deployment (#53b) |
| Perpetual | `TradingSymbol` | the same placement + `PerpLedgerService.markets` | `PerpLedgerService` + spot escrow/bridge | one registration per active deployment (#53b) |
| Delivery futures | `TradingSymbol` + `DeliveryLedgerService.contracts` (static or planner-generated) | the same placement (packed supervisor shard) | `DeliveryLedgerService` + spot escrow/bridge | one `MarketDataRegistration` per contract (`product: delivery`) + derived mark source |
| Options | `OptionUnderlying` + `OptionExpiry` + `OptionSeries` + options-ledger contract | dedicated `TradingSymbol`/`SymbolShard` + `OptionLedgerService` | `OptionLedgerService` + options bridge | one `MarketDataRegistration` per contract |

The normalized `LiveContract` view that joins these columns is
[`CONTRACT_BILLBOARD.md`](./CONTRACT_BILLBOARD.md). `MarketDataRegistration` covers options,
delivery, spot and perpetual; the registration, engine publisher and `LiveContract.feed` share
one derivation in `k8s_control_plane/src/feed.rs`. Delivery contracts also project `LiveContract`
(`product: delivery`) and their mark sources are derived from the delivery cells by the
market-data renderer.

### 3.1 Core control plane

`Cell`, `SymbolShard`, `TradingSymbol`, `SymbolDeployment`, `SymbolRoute` and `MarketDataService`
hold the cell/shard/placement/feed inputs. They do not hold slots or ports inside
`SymbolShard.spec`; that belongs to `SymbolDeployment`.

- `Cell.spec`: cluster id, region, kube context, namespaces, capacity, storage classes, gateway
  and observability endpoints.
- `SymbolShard.spec`: image/replicas/class, packing, network base port, storage, Raft read
  policy/snapshot/fsync, release and upgrade strategy.
- `TradingSymbol.spec`: symbol id, asset metadata, tick/lot, fee asset policy, STP and owner;
  status carries config lock/hash.
- `SymbolDeployment.spec`: symbol/shard reference, generation, slot/http port, `raftIdOffset`,
  image/resources override and desired state.
- `SymbolRoute.spec`: symbol/cell/active deployment and shadow/rollback references.
- `MarketDataService.spec`: transport/feed groups, static symbols, discovery, history and workers.

### 3.2 Ledger cells

`LedgerService`, `PerpLedgerService`, `DeliveryLedgerService` and `OptionLedgerService` own the
ledger topology and worker deployment inputs:

- voters/replicas, storage, API/Raft/status ports, image/release, WAL/snapshot policy;
- spot ledger workers (ingestor/dispatcher) and the escrow user;
- perp markets (instrument references and engine target ids), the spot escrow, the instrument
  bootstrap ConfigMap and the dispatcher/ingestor/bridge/mark/funding/liquidator workers;
- delivery contracts (target/contract ids, expiry/settlement terms, fees/margin/mark config), the
  spot escrow/routes, `contracts.json` and one `<name>-workers` supervisor ConfigMap/Deployment
  hosting dispatcher/ingestor/bridge/mark/expiry/liquidator children;
- options contracts/risk policy references and the rendered `contracts.json`/`risk-policy.json`,
  plus dispatcher/ingestor/bridge and per-contract expiry/risk workers.

The ledger's actual balances, positions, orders, outbox, cursor and settlement state live in the
ledger's Raft log/snapshot on its PVC, **not** in these CRs. A
`PerpLedgerService`/`DeliveryLedgerService`/`OptionLedgerService` reference is a location and
configuration, not a copy of the ledger.

### 3.3 Options catalog and listing status

`OptionUnderlying`, `OptionExpiry`, `OptionSeries` and `OptionsRiskPolicy` are the reference-data
registry:

- underlying code/quote asset/underlying id;
- expiry timestamp, last trade and settlement timestamps;
- contract series (engine symbol, target, contract id, strike, right, multiplier, tick/lot,
  settlement style, fees, leverage/position caps);
- per-underlying risk policy (standard/market-maker caps, IM/MM floors, buffers, close-only
  thresholds).

The operator writes `OptionExpiry`/`OptionSeries` status through the phase machine
`Trading → CloseOnly → Expired → Settling → Settled → Delisted` and mirrors the same phases in
`OptionLedgerService.status.listings`. The options ledger remains authoritative for the applied
contract spec and settlement record.

### 3.4 Order entry and terminal

- `OrderSystem.spec.targets`: one entry per engine/symbol, with optional `ledgerAddr`/`ledgerTarget`
  (spot), `perpLedgerAddr` (perp), `deliveryLedgerAddr`/`deliveryMarkAddr`/`deliveryContract`/
  `deliveryTarget` and contract terms (delivery), or `optionsLedgerAddr`/`optionsContract`/
  `optionsTarget`/`optionsUnderlying`/`marketDataAddr` (options). The operator renders
  `targets.json` and the BFF reads it at start.
- `OrderSystem.spec.shards`, `autoscaling`, `ingress` and image/release are BFF deployment inputs.
- `TradingTerminal.spec`: terminal image/replicas/ingress, `mdUpstream`, `deskUpstream`, DNS
  resolver and autoscaling; the operator renders the Deployment/Service/Ingress/PDB/HPA and
  NetworkPolicies.

Neither the BFF nor the terminal reads etcd; they read `/demo/api/*`, `/options/v1/*`, `/md/*`
and the rendered CR-derived state through the API server / ConfigMaps.

### 3.5 Market-data registration

`MarketDataRegistration` is the per-contract discovery object. It is stored in etcd like any CR
and read by the market-data service through the API server. The document carries:

- `registration_id`, `schema`, `generation`, `cell`, `family`, `product`;
- `symbol`/`symbol_id`, base/quote assets;
- `feed` (transport, subject prefix or Aeron channel, stream base, wire version, snapshot cadence);
- `engine` (id, HTTP/gRPC address, release);
- `contract` metadata (expiry and, for options, strike/right/multiplier/settlement style; for
  delivery, phase/contract type/alias/window);
- `heartbeat_ms`/`started_at_ms`.

One registration exists per contract. The options family supervisor and delivery renderer create
it before enabling the target; the market-data service adds the feed/WS/history runtime and
reports readiness. Spot and perpetual registrations are also operator-rendered per active engine
deployment; static `MarketDataService` feed groups remain supported for the quickstart compatibility
path.

## 4. Control-plane built-ins

The manager and operator themselves are ordinary Kubernetes objects:

```text
/registry/namespaces/match-control
/registry/namespaces/match-eu-1
/registry/apps/deployments/match-control/match-manager
/registry/apps/deployments/match-control/match-operator
/registry/services/specs/match-control/match-manager
/registry/serviceaccounts/match-control/match-manager
/registry/serviceaccounts/match-control/match-operator
/registry/coordination.k8s.io/leases/match-control/match-engine-operator
/registry/rbac.authorization.k8s.io/clusterroles/match-manager-crd
/registry/rbac.authorization.k8s.io/clusterroles/match-operator
/registry/rbac.authorization.k8s.io/clusterrolebindings/match-manager-crd
/registry/rbac.authorization.k8s.io/clusterrolebindings/match-operator
```

The active Lease holder is the only operator replica that reconciles. The manager and operator
ServiceAccounts use projected tokens; this deployment does not create long-lived application
Secrets. The manager's audit log is in memory in the reference implementation and is not in etcd.

Ingestor workers also use `coordination.k8s.io/v1` Leases (`<cell>-ingestor-<target>`), and the
history writer uses its per-symbol Lease. Those Leases are liveness/ownership records; they are not
contract state.

## 5. Engine/workload metadata

The operator renders one set of objects per shard/cell. Their etcd entries are metadata and
pod-template desired state only:

```text
/registry/apps/statefulsets/match-eu-1/<shard>
/registry/pods/match-eu-1/<shard>-<ordinal>
/registry/services/specs/match-eu-1/<shard>-headless
/registry/services/specs/match-eu-1/<shard>-metrics
/registry/services/specs/match-eu-1/<shard>-leader        # dedicated shards only
/registry/configmaps/match-eu-1/<shard>-shard
/registry/policy/poddisruptionbudgets/match-eu-1/<shard>
/registry/networking.k8s.io/networkpolicies/match-eu-1/<shard>
/registry/persistentvolumeclaims/match-eu-1/data-<shard>-<ordinal>
```

- The `StatefulSet` stores the pod template, volume claim template and update strategy.
- `Pod` entries are runtime metadata; kubelet updates their status frequently and etcd churn here
  is normal.
- `ConfigMap/<shard>-shard` stores `processes.json` (supervisor children) and `slots.json`
  (slot/port/deployment ownership), not engine data.
- Options/perp cells add their own `StatefulSet`/`Service`/`ConfigMap`/`Deployment`/`PDB`/
  `NetworkPolicy` objects. The options bootstrap ConfigMap holds `contracts.json`/
  `risk-policy.json`; the perp bootstrap ConfigMap holds `instruments.json`.
- PVC entries store claims and bound-volume metadata. The actual WAL, snapshot, order book, event
  window, bar archive and ledger state live on the volume/ledger, not in etcd.
- The gRPC/HTTP addresses, leader labels and Service selectors are Kubernetes metadata. A leader
  label is on the Pod, and the dedicated leader Service selects it.

## 6. What is not in etcd

| Data | Where it lives |
|---|---|
| Engine WAL, snapshots, order book, sequence, retained match events | Engine PVC under `/data/<symbol>-<ordinal>` |
| Spot/perp/options/delivery balances, positions, orders, outbox, cursors | Product ledger Raft log/snapshot on its PVC |
| Option contract application/settlement records | Options ledger Raft state; CR status mirrors phases |
| Market-data feed and JSONL archives | Feed/archive files or object storage |
| Manager audit/approval history | In-memory in the reference manager; external append-only store in production |
| Prometheus time series and logs | Prometheus/Loki or the configured observability backend |
| Large backups of engine/ledger PVCs | `VolumeSnapshot`/`VolumeGroupSnapshot` or object storage |
| Application secrets and TLS keys | External secret store or Kubernetes Secrets if explicitly configured |

## 7. Write and watch behaviour

The manager writes CRs; the operator watches them, renders workloads and writes status back through
the `/status` subresource. Market data lists `MarketDataRegistration` read-only (the API watch is
available but not used by the current poll loop). The
manager, operator, market data, ledgers, BFF, workers and terminal never open an etcd connection.

Implications:

- **Status updates are the main control-plane write load.** The operator reconciles every few
  seconds, but `write_status` skips unchanged objects. Plan etcd capacity and watch fan-out for
  status changes, not for the small spec bodies.
- **Every spec update increments `metadata.generation` and `resourceVersion`.** `resourceVersion`
  changes on status writes too; do not use it as a business version. Use the product `generation`
  (`SymbolDeployment.spec.generation`, option `generation`) or the proposed billboard `revision`.
- **Status and spec share one etcd value.** A large status (per-pod readiness, conditions, rollout
  counters, contract listings) increases the object size and rewrite cost. Keep status compact;
  paginate or split listings if a family grows to hundreds of contracts.
- **`managedFields` can be significant.** A StatefulSet adopted from `kubectl apply` can carry
  client-side ownership in addition to the operator's server-side apply fields. This is metadata,
  not engine state.
- **No direct etcd clients.** The manager/operator ServiceAccounts have RBAC only for the catalog
  CRDs, their status subresources, the Kubernetes resources the operator manages, the
  `MarketDataRegistration` read/write path and the manager's read-only `nodes`/`pods` image
  inventory. A direct etcd connection is unsupported and would bypass the API server's validation,
  watch and audit paths. The proposed billboard keeps this rule (see
  [`CONTRACT_BILLBOARD.md`](./CONTRACT_BILLBOARD.md)).

## 8. Live contract billboard

The current federation is documented above. The normalized `LiveContract` projection, its
canonical JSON, grouping/chain revision, settlement block, revision gates and direct-etcd
alternative are in [`CONTRACT_BILLBOARD.md`](./CONTRACT_BILLBOARD.md).

Short version:

- etcd is already the storage via the API server; do not add direct etcd clients.
- **B1 implemented:** the operator writes one `LiveContract` per spot, perpetual and option
  contract. The object name is `<product>-<contract_id>`; `spec` holds immutable terms and
  engine/feed/ledger/grouping references, `status` holds phase/readiness/leader/revision.
  Unchanged reconciles are not written, so `status.revision` is stable and increments only on a
  projected change.
- The operator loads existing `LiveContract` objects during its normal catalog load; the manager's
  CRD catalog store ignores the derived kind. The API server still owns watch/RBAC/status.
- **Landed slices:** spot/perp feed registration and the `LiveContract` feed block (#53b), the
  per-family group/chain revision and reader refresh (#53c), and the settlement/tombstone and
  revision-recovery gates (#53d, 2026-12-14). **Remaining:** the optional direct-etcd service for
  non-Kubernetes deployments (#53e).
- Keep the ledger authoritative for balances/positions and settlement; the billboard references,
  never duplicates, the immutable ledger record.

## 9. Backup and restore

- A **cluster etcd snapshot** captures the CRDs, CRs, Deployments, StatefulSets, Services,
  ConfigMaps, PDBs, NetworkPolicies, Pod/PVC metadata, Leases, RBAC and `MarketDataRegistration`
  objects. It does not contain the bytes inside the engine/ledger PVCs.
- `crd-backup`/`crd-restore` export desired state only. They do not include status, built-in
  workloads, Leases, RBAC or PVC data. The newer `backup` command writes a checksummed bundle
  (`catalog.json`, `backup.json`, `SHA256SUMS`, optional `etcd.snapshot.db`) and also captures
  `VolumeGroupSnapshot`/`VolumeSnapshot` volume data. `backup-verify` checks the bundle;
  `restore --drill` restores and hashes the snapshots; `restore --apply-crds` merges a selective
  CRD subset and `--restore-volumes` creates prefixed PVCs. Apply `deploy/rbac.yaml` for the
  `match-backup` ServiceAccount. The tool never connects to etcd directly, so an etcd snapshot must
  be produced externally and is preserved/checksummed, not restored, by the CLI. The scheduled
  `deploy/backup.yaml` path uploads the same checksummed bundle and a signed drill to object
  storage, prunes by retention and runs an hourly freshness check. It does not upload engine/ledger
  PVC data; that remains in the CSI snapshot backend.
- For a full engine/ledger restore, restore all PVCs of the cell/shard from the same snapshot set
  (or the storage-specific equivalent) and restore the CR catalog separately. A cluster without CSI
  snapshot support can use `backup --crd-only` for the desired-state layer.
- `backup --kind shard|ledger|perp-ledger|option-ledger` selects the cell's PVCs and catalog; the
  options/perps cells have their own labels/selector.
- Never restore an old etcd snapshot over a live cluster just to recover one symbol; use selective
  CR restore and the normal operator reconciliation path.

## 10. Quick inspection

Use the API server, not etcd:

```sh
kubectl get crd | grep matching.io
kubectl -n match-eu-1 get cells,symbolshards,tradingsymbols,symboldeployments,symbolroutes
kubectl -n match-eu-1 get marketdataservices,marketdataregistrations
kubectl -n match-eu-1 get ledgerservices,perp-ledgerservices,option-ledgerservices
kubectl -n match-eu-1 get optionunderlyings,optionexpiries,optionseries,optionsriskpolicies
kubectl -n match-eu-1 get ordersystems,tradingterminals
kubectl -n match-eu-1 get option-ledgerservices options-qqq -o jsonpath='{.status.listings}'
kubectl -n match-control get lease match-engine-operator -o yaml
kubectl -n match-eu-1 get sts,svc,cm,pdb,networkpolicy,pvc
```

For a catalog or complete cell backup:

```sh
cargo run --manifest-path k8s_control_plane/Cargo.toml --bin k8s-control-plane -- \
  crd-backup --out /tmp/crd-catalog.json

cargo run --manifest-path k8s_control_plane/Cargo.toml --bin k8s-control-plane -- \
  backup options-qqq --kind option-ledger --crd-only \
  --namespace match-eu-1 --out /tmp/options-catalog --overwrite
