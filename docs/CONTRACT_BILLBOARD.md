# Live contract billboard (etcd-backed)

**Status:** B1 (`#53a`) implemented 2026-12-12; B2 (`#53b`) implemented
2026-12-13; B3 (`#53c`) and B4 (`#53d`) implemented 2026-12-14; the `#53f` consumer
consistency fixes landed 2026-12-15. The operator projects one
`LiveContract` CRD object per spot, perpetual and option contract and writes
one `MarketDataRegistration` per option contract and per active spot/perpetual
engine deployment. A discovery-enabled market-data service no longer bakes the
static symbol list, so a new spot/perp contract appears without a feed rollout.
B3 adds the compact family `group` projection, per-family chain revisions and
mutable phase/revision re-announcements. B4 adds the immutable settlement block,
close-only/settling gates, tombstones/pruning and revision recovery; the
optional B5 direct-etcd service remains design. The Kubernetes control plane stores its desired state
in etcd and exposes it through the API server. The billboard is the normalized,
watchable **live-contract** read model shared by spot, perpetual and options
components.

**Related documents:** [`ETCD_STORAGE.md`](./ETCD_STORAGE.md) (current etcd keyspace),
[`MARKET_DATA_DISCOVERY.md`](./MARKET_DATA_DISCOVERY.md) (feed registration),
[`KUBERNETES_CONTROL_PLANE.md`](./KUBERNETES_CONTROL_PLANE.md),
[`options/OPTIONS_SYSTEM_DESIGN.md`](./options/OPTIONS_SYSTEM_DESIGN.md) (§2.7, §4.6).

| Area | Today | Proposed |
|---|---|---|
| Storage | Kubernetes CRDs in etcd via the API server | same; no direct etcd clients |
| Contract record | product-specific CRDs + ledger bootstrap | one operator-written `LiveContract` read model |
| Feed | `MarketDataRegistration` for options, spot and perpetual | registration for all products (B2) |
| Grouping | implicit option series set | explicit group + `chain_revision` |
| Phase | operator/worker/ledger views | one phase/revision in the billboard |
| Settlement | ledger + worker + CR status | immutable `settlement` block + ledger seq |
| Readiness | per-component checks | `ready` + observed revision gates |

```mermaid
flowchart LR
  SYM[Symbol / deployment / route] --> OP[Operator / billboard projector]
  OPT[Option catalog] --> OP
  SVC[Ledger & market-data service CRs] --> OP
  REG[MarketDataRegistration] --> OP
  LEDGER[Ledger / worker status] --> OP
  OP -->|one writer| LC[LiveContract CRs]
  LC -->|watch + revision gate| MD[Market data]
  LC --> BFF[Order BFF]
  LC --> DISP[Dispatcher / ingestor]
  LC --> WORK[Expiry / risk / funding workers]
  LC --> TERM[Terminal / chain]
```

---

## 1. The problem

Three different questions are currently answered from three different places:

| Question | Spot | Perpetual | Options |
|---|---|---|---|
| What is the contract? | `TradingSymbol` | `TradingSymbol` + `PerpLedgerService.markets` | `OptionUnderlying` / `OptionExpiry` / `OptionSeries` + options-ledger contract |
| Where does it trade? | `SymbolDeployment` / `SymbolRoute` | same | dedicated `TradingSymbol` / `SymbolDeployment` + `OptionLedgerService` |
| Where is its feed? | static `MarketDataService` feed group | static feed group | per-contract `MarketDataRegistration` |
| What is its ledger cell? | `LedgerService` | `PerpLedgerService` | `OptionLedgerService` |
| What phase is it in? | deployment status | deployment + ledger status | `OptionExpiry`/`OptionSeries` status + `OptionLedgerService.status.listings` |
| Settlement / expiry | n/a | funding/liquidation ledger state | options-expiry/risk workers + ledger settlement |

A component that needs the live contract today has to know which of those objects to read, how to
join them, and which one wins when they disagree. That is exactly the kind of fan-in a billboard
should remove.

The billboard is **not** the ledger, order book or market-data archive. It is a small,
consensus-backed discovery and status plane:

- immutable contract terms and identity;
- engine, feed, ledger and risk coordinates;
- grouping (underlying/expiry/chain);
- lifecycle phase and readiness;
- settlement/expiry facts (or a pointer to the immutable ledger record).

Balances, positions, orders, fills, WAL and snapshots stay in their product ledgers and PVCs.

The Consumers column names the intended consumer. Today no product service watches `LiveContract`
directly: runtime paths consume the operator-rendered target files and `MarketDataRegistration`
(see §7.1.1).

| Need | Billboard slice | Intended consumers |
|---|---|---|
| Contract grouping / chain | `grouping.group`, `grouping.expiry_ts`, `grouping.chain_revision` | market data, terminal, BFF chain read, option supervisor |
| Market-data discovery | `feed.registration`, `feed.ready` (`status.history_ready` reserved) | market data, supervisor, BFF/terminal gates |
| Engine placement | `engine.*` | operator, BFF, dispatcher/ingestor, monitoring |
| Ledger/contract binding | `spec.ledger` (options), `contract_hash` | BFF, dispatcher/ingestor, expiry/risk workers; `contract_hash` gates the projection spec patch |
| Settlement | `status.phase`, `settlement.*` | expiry worker, risk worker, BFF, terminal, reconciliation |
| Expiry | `terms.expiry_ts`/`last_trade_ts`/`settlement_ts`, `status.phase` | expiry worker, supervisor, market data retire, terminal |
| Risk freshness | `risk.epoch`/`risk.healthy` (reserved, currently `None`) | future BFF ticket/risk gate; options ledger/pricer remain authoritative today |

---

## 2. What already exists

### 2.1 Kubernetes CRDs are already etcd-backed

The control plane has sixteen catalog CRDs plus the auxiliary `MarketDataRegistration` CRD. They
are stored by the Kubernetes API server in etcd; the manager, operator, market-data service and
workers never open an etcd client. The operator writes status through `/status`; readers use the
API server's list/watch and RBAC. [`ETCD_STORAGE.md`](./ETCD_STORAGE.md) maps the keyspace.

This is the important answer to “didn't we use etcd registration for the control plane?”: yes, but
through Kubernetes objects, not a bespoke etcd client. That model already gives us consensus,
watch, optimistic concurrency, admission validation, audit, RBAC and backup.

### 2.2 The feed registration is a real billboard already

`MarketDataRegistration` is one CR per option contract and one per active spot/perpetual engine
deployment (#53b). The operator creates it before enabling the target; every market-data instance
lists/reconciles the CR through the API server
(the current loop polls; a long-lived watch cache is a later phase), adds the feed and WebSocket
streams, and reports `ready` through `/discovery/status` and `/ready`. The ledger/BFF target is enabled only after the feed-ready acknowledgement. This is the
closest thing to a live contract billboard today, but it carries only feed/display metadata — not
the common contract, ledger, risk, grouping and settlement state.

### 2.3 The rest is a set of product-specific registries

- **Spot:** `TradingSymbol`, `SymbolShard`, `SymbolDeployment`, `SymbolRoute`, `LedgerService`,
  `OrderSystem` targets and `MarketDataService` feed groups. The operator applies
  `ConfigureSymbol` and waits for pretrade readiness.
- **Perpetual:** the same engine placement objects plus `PerpLedgerService` (markets, instrument
  bootstrap ConfigMap, dispatcher/ingestor/bridge/mark/funding/liquidator workers). The instrument
  list is rendered into `instruments.json`; feed groups are static.
- **Delivery futures:** the same engine placement objects plus `DeliveryLedgerService`
  (current/next-quarter contracts, optional quarterly listing/rollover planner, bootstrap
  ConfigMap, one worker supervisor hosting dispatcher/ingestor/bridge/mark/expiry/liquidator
  children), delivery `OrderSystem` targets, per-contract `MarketDataRegistration` (including
  product `delivery` discovery) and `LiveContract` (`product: delivery`) entries with ledger
  binding, engine/feed gates and expiry/alias terms. Delivery mark sources are derived by the
  market-data renderer from the delivery cells instead of being enumerated on
  `MarketDataService`. The delivery lifecycle phase comes from the replicated contract status
  reported by the ledger console summary; the desired contract spec is only the fallback when the
  ledger has not been observed, so expiry, settlement and delisting cannot be masked by a stale
  `trading` status in the CR spec. Both the `LiveContract` phase and each per-contract
  `MarketDataRegistration.contract.phase` follow that projected lifecycle.
- **Options:** the catalog CRDs plus `OptionLedgerService` (contract/risk bootstrap, workers),
  per-contract `MarketDataRegistration`, and the options ledger's replicated
  `ConfigureContract`/`SetRiskPolicy` state. `OptionExpiry`/`OptionSeries` status and
  `OptionLedgerService.status.listings` mirror `Trading → CloseOnly → Expired → Settling → Settled
  → Delisted`.

This is a useful foundation, but it is a **federated** billboard: every consumer joins the same
facts differently. Options and delivery contracts have per-contract discovery objects and
`LiveContract` projections; spot and perpetual registrations are operator-rendered per active
engine deployment.

---

## 3. Gaps

1. **No canonical live-contract object.** The contract identity, terms, engine, feed, ledger, risk
   and phase are spread across up to seven objects.
2. **Options terms live twice.** `OptionSeries`/`OptionExpiry` and the options ledger's
   `OptionContractSpec` are both authoritative for different fields; the billboard needs an
   explicit contract hash/version and a pointer to the ledger contract.
3. **Spot and perpetual feeds were static (B2 fixed).** The operator now renders one
   `MarketDataRegistration` per active spot/perp deployment; a discovery-enabled service learns
   the symbol without a spec change or rollout.
4. **Grouping is implicit.** An option chain is the set of `OptionSeries` sharing an
   underlying/expiry; there is no chain revision that tells a terminal or market-data service that
   the strike set or its phase changed.
5. **Settlement/expiry is split.** The expiry worker, the operator's listing status and the ledger
   settlement record are three views; a component that must block new risk on “settling” has to
   read all three.
6. **Readiness is not uniform.** Engine leader/quorum, feed `/ready`, ledger contract applied,
   risk checkpoint freshness and worker leases are checked by different components.
7. **Bare metal has no billboard.** NATS discovery and the file adapter cover the feed, but there is
   no equivalent for contract terms, grouping and settlement.
8. **No explicit revision/gate.** `resourceVersion` changes on status writes; it is not a business
   contract version. There is no “wait until the billboard has observed revision N” gate.

---

## 4. Design principles

1. **The billboard is metadata, not state.** Never put balances, positions, orders, fills, WAL,
   snapshots or raw market data in it.
2. **Immutable terms, mutable status.** A changed deliverable is a new contract ID, never a mutation
   of a live contract. Status carries phase/readiness/settlement.
3. **One writer, many watchers.** The operator (or a dedicated projector) writes; engines, market
   data, BFF, terminal and workers only read/watch.
4. **Monotonic revision.** Every accepted contract/status/group change increments a billboard
   `revision`; consumers record `observedRevision` before using the object.
5. **Kubernetes-native by default.** etcd is the storage; the API server is the contract. No product
   service opens an etcd client.
6. **Same document everywhere.** The JSON shape is shared by the CRD, the NATS/file fallback and a
   future direct-etcd service.
7. **Idempotent and tombstoned.** Creating the same contract twice is a no-op; retirement is a
   tombstone with a reason and a retention window; settlement is append-only.
8. **Fail closed for new risk.** A stale/unknown contract blocks new risk but never blocks cancel,
   reduce-only or expiry/settlement.
9. **The ledger stays authoritative for money and contract application.** The billboard carries a
   contract hash and references; a mismatch with the ledger contract blocks the target rather than
   letting the projection become a second contract authority.

---

## 5. Canonical `LiveContract` document

One document per contract. Spot and perpetual use the same shape with product-specific fields
omitted; options fill the derivation/expiry blocks.

```json
{
  "schema": 1,
  "revision": 42,
  "cell": "eu-1",
  "product": "option",
  "contract_id": "qqq-261225-500-c",
  "symbol": "qqq-options",
  "symbol_id": 11,
  "family": "QQQ-261225",
  "generation": 1,
  "contract_hash": "blake3:...",
  "terms": {
    "asset_class": "etf",
    "base": "QQQ",
    "quote": "USD",
    "settlement": "USD",
    "tick": "0.01",
    "lot": "1",
    "price_decimals": 2,
    "quantity_decimals": 0,
    "min_order": "1",
    "max_order": "1000",
    "multiplier": "100",
    "strike": "500",
    "right": "call",
    "exercise_style": "european",
    "settlement_style": "cash",
    "expiry_ts": 1798156800000,
    "last_trade_ts": 1798070400000,
    "settlement_ts": 1798243200000,
    "fee": { "maker": "0", "taker": "0" },
    "price_band_bps": 500,
    "max_leverage": 5
  },
  "engine": {
    "engine_id": "me-qqq-options-0",
    "shard": "me-qqq-options",
    "packing": "supervisor",
    "http_addr": "me-qqq-options-leader.match-eu-1.svc.cluster.local:21501",
    "grpc_addr": "me-qqq-options-leader.match-eu-1.svc.cluster.local:22501",
    "members": [
      { "pod": "me-qqq-options-0", "http_addr": "me-qqq-options-0.me-qqq-options-headless.match-eu-1.svc.cluster.local:21501", "raft_addr": "me-qqq-options-0.me-qqq-options-headless.match-eu-1.svc.cluster.local:22501" },
      { "pod": "me-qqq-options-1", "http_addr": "me-qqq-options-1.me-qqq-options-headless.match-eu-1.svc.cluster.local:21501", "raft_addr": "me-qqq-options-1.me-qqq-options-headless.match-eu-1.svc.cluster.local:22501" },
      { "pod": "me-qqq-options-2", "http_addr": "me-qqq-options-2.me-qqq-options-headless.match-eu-1.svc.cluster.local:21501", "raft_addr": "me-qqq-options-2.me-qqq-options-headless.match-eu-1.svc.cluster.local:22501" }
    ],
    "symbol_id": 11,
    "release": "k8s-nats-arm64-v12",
    "ready": true,
    "leader": "me-qqq-options-0"
  },
  "feed": {
    "registration": "options-qqq-1",
    "transport": "nats",
    "subject_prefix": "md.eu-1.qqq-options-marketdata",
    "stream_base": 2001,
    "wire_version": 7,
    "ready": true,
    "history_ready": true,
    "observed_at_ms": 1796815672000
  },
  "ledger": {
    "kind": "option",
    "service": "options-qqq",
    "addr": "options-qqq.match-eu-1.svc.cluster.local:7400",
    "target": 31,
    "contract": 1,
    "applied_seq": 620,
    "contract_applied": true
  },
  "risk": {
    "policy_epoch": 2,
    "checkpoint_epoch": 20,
    "checkpoint_ts_ms": 1796815671000,
    "underlying_price": "501.10",
    "healthy": true,
    "max_age_ms": 5000
  },
  "grouping": {
    "group": "QQQ-261225",
    "underlying": "QQQ",
    "expiry_ts": 1798156800000
  },
  "status": {
    "phase": "trading",
    "ready": true,
    "close_only": false,
    "message": "trading until 1798070100000",
    "chain_revision": 43,
    "group": {
      "name": "QQQ-261225",
      "underlying": "QQQ",
      "expiry_ts": 1798156800000,
      "phase": "trading",
      "close_only": false,
      "chain_revision": 7,
      "contracts": 21,
      "ready_contracts": 21
    },
    "observed_revision": 42,
    "updated_at_ms": 1796815672000
  },
  "settlement": null,
  "source": {
    "owner": "match-operator",
    "observed_generation": 6,
    "projected_from": [
      "OptionSeries/qqq-261225-500-c",
      "OptionExpiry/qqq-261225",
      "OptionLedgerService/options-qqq",
      "MarketDataRegistration/options-qqq-1"
    ]
  },
  "created_at_ms": 1796811100000,
  "updated_at_ms": 1796815672000
}
```

### 5.1 Field rules

| Field | Rule |
|---|---|
| `contract_id` | Stable public ID. A new strike/expiry/right or changed deliverable is a new ID; never reuse a retired ID |
| `generation` | Increments when the engine data directory or sequence space is reset |
| `contract_hash` | Hash of canonicalized `terms`; the operator's projection uses it as the reconcile terms-changed gate (a changed hash patches the spec; equal hashes compare only placement/feed/grouping metadata) |
| `terms` | Immutable for the life of the contract; validated against the ledger spec and the engine `ConfigureSymbol`. `tick`/`lot` are the order-book increments; `priceDecimals`/`quantityDecimals` are the canonical symbol-level display/acceptance accuracy, propagated into `MarketDataRegistration` (`price_decimals`/`price_tick`/`quantity_decimals`/`quantity_step`), the order-system target catalog, `/info`, exchangeInfo and the terminal (so BTC perp prices render at 2 decimals instead of raw 18-digit wire values) |
| `engine` | Placement/leader/release view; not an order-book source. `packing` is `dedicated` or `supervisor`; `members` is the per-contract three-voter member set (pod + child HTTP/Raft ports) so the BFF/dispatcher/ingestor can follow the contract leader without a per-contract leader Service. |
| `feed` | Feed registration identity and readiness; the full registration document remains in `MarketDataRegistration` |
| `ledger` | Options ledger cell, target/contract id. Spot/perp remain `None` (reserved; #53f) |
| `risk` | Reserved (#53f), currently `None`; risk checkpoints stay in the product ledgers/pricer |
| `grouping` | Chain/family key and the revision of the strike/expiry set |
| `status.phase` | See the lifecycle below |
| `settlement` | Null until settled; then an immutable record (price, timestamp, sources/quorum, evidence, ledger seq) |
| `revision` | Monotonic per contract; B1 increments it only when the projected spec/status changes (unchanged reconciles are not written). `status.group.chainRevision` is the per-family revision (B3). |
| `source` | Audit trail: owner, observed generation and the objects projected into this record |

**Reserved status fields (#53f).** The following schema fields are intentionally
reserved and are not gates today:

| Field | Current value | Reason / owner |
|---|---|---|
| `status.history_ready` | `false` | A future history-writer acknowledgement; the operator already gates options feed readiness on its own history probe, and no product consumes this field. |
| `status.risk` | `None` | A future replicated risk-checkpoint projection; options risk epochs/marks remain ledger/pricer-authoritative. |
| `status.ledger_applied_seq` | `None` | A future ledger sequence projection; product ledgers own their applied sequence and no consumer gates on it. |
| spot/perp `spec.ledger` | `None` | Options populate `spec.ledger`; spot/perp ledger bindings are still per `LedgerService`/`PerpLedgerService` and are reserved for a later slice. |

No product service lists or watches `livecontracts` directly: the BFF and
workers consume the operator-rendered target files, and market data consumes
`MarketDataRegistration`. The terminal's exchangeInfo catalog
refresh is a projection of the BFF's loaded target catalog, not a direct
Kubernetes watch.

### 5.2 Lifecycle

```text
announced -> initializing -> feed_pending -> ready -> trading
                                                   ├─ close_only
                                                   ├─ expired
                                                   └─ settling -> settled -> delisted
failed <-------------------------------------------┘
```

- **announced**: contract terms and IDs allocated; no engine/feed yet.
- **initializing**: engine group starting/initialized and `ConfigureSymbol` applied.
- **feed_pending**: registration created; waiting for market-data `ready` (and `history_ready`
  once that reserved field has a producer/consumer).
- **ready**: feed and ledger contract applied; target may be enabled.
- **trading**: risk checkpoint fresh and the engine is leader/quorate.
- **close_only**: no new risk-increasing orders; cancels/reduce-only allowed.
- **expired**: last trade passed; working orders cancelled.
- **settling**: settlement price/evidence being recorded and positions settled.
- **settled** / **delisted**: immutable settlement exists; history remains queryable.
- **failed**: a required step failed; `status.message` carries the reason; an alert fires.

The operator is the only writer of `status.phase`. Product workers report facts through their own
status/`/ready`; the operator projects them. For example, the expiry worker reports
`settlement_price`/`settlement_seq`, and the operator writes `settling`/`settled` plus the immutable
settlement block. The ledger remains authoritative for balances and positions.

---

## 6. Etcd key layout (conceptual)

If the billboard is modeled directly in etcd (or as CRDs whose keys are derived this way), use a
small, product-scoped layout. Do not put a whole chain in one value.

```text
/matchengine/<cell>/billboard/<product>/contract/<contract_id>     # immutable spec + refs
/matchengine/<cell>/billboard/<product>/status/<contract_id>       # mutable phase/readiness
/matchengine/<cell>/billboard/<product>/revision                   # monotonic revision
/matchengine/<cell>/billboard/group/<family>/<expiry_ts>           # membership + chain revision
/matchengine/<cell>/billboard/feed/<symbol>                        # projected registration
/matchengine/<cell>/billboard/settlement/<contract_id>             # immutable, write-once
/matchengine/<cell>/billboard/lease/<component>/<id>               # TTL/heartbeat liveness
```

Rules:

- One etcd transaction creates/updates the contract spec, status and revision. The write fails on a
  stale `revision` (compare-and-swap).
- `settlement/<contract_id>` is immutable after creation; a second write with different content is
  rejected.
- `group/<family>/<expiry>` carries the ordered strike list or a bounded strike-range descriptor
  plus `chain_revision`; changing membership bumps it.
- `lease/*` uses etcd TTL leases for live component presence; contract presence itself is not a
  TTL — retirement is an explicit tombstone.
- Watchers start from a known revision and re-list on compaction. Never treat event order alone as
  state.
- The etcd value is the canonical JSON; keys are routing/listing only.

The Kubernetes realization below keeps exactly this model, but maps the keys to CRDs and lets the
API server handle transactions/watch/RBAC.

---

## 7. Kubernetes-native realization (recommended)

### 7.1 Add one read-model CRD

Add a `LiveContract` (or `ContractBillboard`) CRD:

- one namespaced object per contract;
- `spec` = immutable terms + references (engine/feed/ledger/group IDs), `status` = phase,
  readiness, risk, settlement, observed revision;
- `metadata.generation` tracks spec changes; `status.observedGeneration` tracks projection;
- the operator projects it from the existing CRDs and ledger status; no component writes it;
- one `LiveContract` per contract avoids the 1.5 MiB etcd value limit and lets clients watch only
  the contracts they need.

Do **not** replace the existing CRDs in the first phase. `TradingSymbol`, `SymbolDeployment`,
`OptionSeries`, `OptionExpiry`, `OptionLedgerService`, `MarketDataRegistration` and the ledger
bootstrap remain the inputs. The billboard is the normalized projection.

#### 7.1.1 B1 implementation (2026-12-12)

`LiveContract` is a namespaced `matching.io/v1` CRD (`livecontracts`) with the
status subresource enabled. The operator is the only writer; it lists the
existing objects during its normal catalog load and projects the current
catalog plus engine/market-data/ledger observations once per reconcile.

- Object name: `<product>-<contract_id>` (for example
  `option-qqq-261225-500-c`, `spot-gbpusd`, `perp-btcusdt-perp`), always a DNS
  label.
- `spec` holds the immutable identity and terms (`contract_id`, `symbol`,
  `symbol_id`, `family`, `generation`, `contract_hash`), engine placement and
  member set, feed identity, the optional product ledger reference, grouping
  and the audit `source` list.
- `status` holds `revision`, `observed_revision`, `phase`, `ready`,
  `close_only`, `message`, engine/feed readiness, leader, `contract_applied`,
  `ledger_applied_seq`, optional risk/settlement blocks and timestamps.
- Labels: `matching.io/live-contract=true`, `matching.io/product`,
  `matching.io/cell` and `matching.io/contract-family` for options.
- `status.revision` starts at 1 and increments only when the projected
  spec/status changes; an unchanged reconcile writes nothing. `created_at_ms`
  is preserved and `updated_at_ms`/`feed_observed_at_ms` move only with a
  change.
- B1 populates terms, engine (including the per-contract member set), feed
  identity/readiness, the options ledger reference, grouping and phase for
  spot, perpetual and options. Options phase follows the replicated ledger
  status when available and the listing calendar otherwise. `settlement` is
  populated by B4 from the immutable options-ledger record; `history_ready`,
  `risk`, `ledger_applied_seq` and spot/perp `spec.ledger` are explicitly
  reserved placeholders (#53f) and are not gates. S3 populates
  `status.chain_revision` from `OptionLedgerService.status.chain.revision` and
  adds `status.family_shard` (name/phase/ready/replicas/children, where
  `children` is engine processes per pod). B3 adds `status.group` with the
  per-family phase/revision counts.
- S3 (2026-12-12) annotates the reloadable `<cell>-targets` and
  `<system>-options-targets` files with a root `catalogRevision` and per-target
  `phase`, `chainRevision` and `liveRevision`. B3 (2026-12-14) adds a `groups`
  array and a per-target `group`; `chainRevision` is the family revision from
  `OptionChainExpiry.revision`. The BFF, options-dispatcher and
  options-ingestor log the revision and keep reloading by content hash, so a
  new contract hot-adds without a rollout; the dispatcher skips a reload when
  only the phase/revision annotation changed. Live S3 evidence: 146/146 targets
  annotated at revision 364, one reload per process, four family shards (3
  replicas, 20/42 per-pod children); idle reconciles produce no file change.
- B4 (2026-12-14) projects the immutable options-ledger settlement record into
  `status.settlement` and adds `status.tombstone` for delisted contracts. An
  unchanged/conflicting settlement replay keeps the first record. A read model
  whose source contract disappeared is tombstoned (or kept if already
  tombstoned) and deleted after `retentionUntilMs`; the ledger settlement
  history is never deleted.
- Deployment order: apply `deploy/crds.yaml` (which adds `livecontracts.matching.io`)
  before rolling the operator image, because the operator lists every
  control-plane CRD during `load_view`.

### 7.2 Projection inputs

| Billboard field | Source |
|---|---|
| `terms` | `TradingSymbol` + `OptionSeries`/`OptionExpiry` + options-ledger contract spec / perp instrument |
| `engine` | `SymbolDeployment`/`SymbolRoute` leader and readiness; family-shard membership/member ports; engine `/health`/`/pretrade/status` |
| `feed` | `MarketDataRegistration` + market-data `/discovery/status`/`/ready` |
| `ledger` | `LedgerService`/`PerpLedgerService`/`DeliveryLedgerService`/`OptionLedgerService` + ledger `GetStateDigest`/applied seq |
| `risk` | options/perp risk checkpoint/mark reads |
| `grouping` | `OptionUnderlying` + `OptionExpiry` + `OptionSeries`; perp instrument group |
| `status` | operator phase machine + worker status |
| `settlement` | options ledger settlement record / perp funding/liquidation facts |

### 7.3 Readers

| Component | What it watches | Gate |
|---|---|---|
| Market data | `LiveContract` feed block / `MarketDataRegistration` | feed `ready` + registration revision |
| Order BFF | `LiveContract` target/ledger + `engine.members` | target enabled, contract hash, risk epoch, leader-known |
| Options dispatcher/ingestor | `LiveContract` + ledger status + `engine.members` | contract applied, target not close-only, member quorum |
| Expiry/risk workers | `LiveContract` phase/group/settlement | phase and settlement epoch |
| Terminal | group/chain revision + phases | chain/contract revision |
| Engine bootstrap | `LiveContract` spec | `ConfigureSymbol`/contract spec before trading |

### 7.4 Family supervisor shard

A chain/expiry may use one **supervisor family shard** (the existing spot supervisor mode) instead of one shard per contract:

- one `SymbolShard` with `packing.mode: supervisor` and **3 pods** (voters);
- every pod runs one single-symbol engine process per contract; each contract's Raft group has one
  voter on each pod, so a contract still has 3 voters;
- each contract has its own `TradingSymbol`/`SymbolDeployment`/`SymbolRoute`, slot/http port,
  `raftIdOffset` range, data directory, feed registration and `LiveContract` record;
- `processes.json` adds/removes a contract child without changing the pod template; other
  contracts keep running; this reuses `match_supervisor`, so the matching engine is unchanged;
- `LiveContract.engine.members[]` is the three-member set. The BFF, options-dispatcher and
  options-ingestor follow the per-contract leader address rather than a per-contract leader
  Service; a `LiveContract`-driven target catalog hot-adds the target and member set so a new
  strike does not restart those processes;
- `maxProcessesPerPod` (current cap 20; raising it needs a measured headroom test) bounds the shard; a chain with
  `C = 2 × strikes × expiries` contracts is split across `ceil(C / maxProcessesPerPod)` family shards by
  expiry/strike bucket;
- one pod loss removes one voter from every hosted contract but leaves quorum 2/3 (3 voters) or 3/4 (4 voters); a child crash
  restarts only that child;
- upgrades roll one pod at a time and wait for every hosted contract group to recover quorum.

This is process packing, not a multi-book engine. The engine stays one symbol per process/Raft
group. The current options control plane is dedicated-mode only and rejects non-dedicated shards;
S1–S5 in [`options/OPTIONS_SYSTEM_DESIGN.md`](./options/OPTIONS_SYSTEM_DESIGN.md) §2.2 implement the
supervisor family mode, member-set routing, group revisions and live drills. A multi-book engine
group is a deferred alternative for a much denser chain
([`options/OPTIONS_ENGINE_GROUPING.md`](./options/OPTIONS_ENGINE_GROUPING.md)).

### 7.5 Write ownership

Only the operator (or a dedicated `billboard` projector running under the operator's identity)
writes `LiveContract`. Product services never write it; they expose facts:

- market data: `/ready`, `/discovery/status` (and later a status subresource);
- ledgers: applied sequence, contract state, settlement record;
- engine: health/leader/pretrade status;
- workers: phase/settlement decisions through the ledger or their own status.

This preserves one audit trail and avoids two writers racing on phase.

### 7.6 Grouping and chain revision

`OptionExpiry` already groups a family's series. Add a group projection:

```text
LiveContract/group?  or  a small ContractGroup CRD:
  cell, family, underlying, expiry_ts,
  contracts [contract_id...] (or a bounded strike range),
  chain_revision,
  phase
```

A terminal or market-data service watches the group revision and re-fetches the chain when it
changes. A new strike/expiry increments `chain_revision`; a phase change (`close_only`/`settling`)
is also a group revision so all consumers see it in one place. Do not put hundreds of full contract
documents in one group object; store IDs or a strike window.

**B3 shape (2026-12-14):** the operator keeps the
`OptionLedgerService.status.chain.revision` cell counter for `catalogRevision`
and adds a monotonic `OptionChainExpiry.revision` that increments only when
that expiry's contract set, readiness or phase changes. Each option
`LiveContract.status.group` carries the family revision, phase and close-only
flag; the reloadable target files carry the same projection. The terminal
re-seeds its chain only when the family revision or the structural target set
changes; market data consumes the mutable phase on the registration. A
standalone per-family object and a Kubernetes watch remain optional only if a
consumer needs a dedicated watch.

### 7.7 Settlement and expiry

The expiry worker remains the decision maker. The billboard records:

- the phase and cutoff times;
- the settlement price, timestamp, source list/quorum and evidence;
- the ledger `SettleExpiryBatch` applied sequence;
- an immutable settlement block once finalized;
- the delisting tombstone and retention deadline.

The operator must never invent a settlement price. If the source quorum is missing, the billboard
stays `expired`/`settling` with a failure reason and an alert; the ledger has no settlement.

### 7.8 Consistency gates

- **Contract hash:** the operator projection compares `contract_hash` as the
  terms-changed gate before patching a `LiveContract` spec; equal hashes compare
  only placement/feed/ledger/grouping metadata. A BFF/ledger term comparison is
  not a separate gate yet; the rendered target files remain the runtime input.
- **Revision gate:** a consumer that sees revision N waits until its cache has applied N before
  serving reads or enabling writes. On reconnect, re-list and compare. B4 makes the reloaded
  target catalog monotonic: the BFF/dispatcher/ingestor ignore a lower `catalogRevision`, and
  market-data discovery ignores a lower family chain revision or a phase regression at the same
  revision.
- **Readiness:** `ready` requires engine leader/quorum, feed ready, ledger contract applied and (for
  risk products) a fresh checkpoint. B4 also clears `ready` once the phase is close-only or later.
  A missing feed or ledger blocks new risk but not cancels or expiry.
- **Close-only/settling:** the options ledger refuses new-risk placements and risk-increasing
  amends after close-only/settling or the last-trade cutoff; the BFF also rejects a non-reduce-only
  placement from a close-only target before the ledger call. Reduce-only cancels/amends remain
  available.
- **Tombstones:** retirement is a status change plus a deletion timestamp/finalizer; history and
  settlement are retained for the configured window. B4's `status.tombstone` is immutable once
  written.

---

## 8. Automated configuration flows

### 8.1 New spot/perp contract

1. Operator allocates `TradingSymbol`/`SymbolDeployment`/`SymbolRoute` and the engine target.
2. Creates the ledger cell/market/instrument (spot `LedgerService`, perp `PerpLedgerService`
   bootstrap) and `MarketDataRegistration` (new for spot/perp).
3. Starts/initializes the engine, applies `ConfigureSymbol`, waits for leader/pretrade readiness.
4. Waits for market-data `ready` and ledger applied sequence.
5. Writes `LiveContract` (`feed_pending` → `ready` → `trading`).
6. BFF/terminal/dispatcher see the new target; no restart.

### 8.2 New options contract in an existing family

1. `OptionSeries`/`OptionExpiry`/`OptionsRiskPolicy` are created/updated by the control plane.
2. Operator validates unique contract/target/series and allocates the engine slot.
3. Writes the ledger contract/risk bootstrap and `MarketDataRegistration`.
4. Starts the engine, `ConfigureSymbol`, then ledger `ConfigureContract`/`SetRiskPolicy`.
5. Waits for feed ready and risk checkpoint.
6. Writes `LiveContract` and bumps the group `chain_revision`.
7. BFF/terminal/dispatcher/workers see the new strike; no market-data restart.

### 8.3 Expiry/settlement

1. Operator/expiry worker advances the phase to `close_only`/`expired`; the billboard revision
   changes.
2. Worker cancels working orders, obtains the settlement price under quorum, records it in the
   ledger and reports the settlement fact.
3. Operator writes `settling`, then `settled` with the immutable settlement block and ledger seq.
4. Feed registration is retired after the drain; history stays queryable; the tombstone survives
   retention.

---

## 9. Direct etcd alternative

If the requirement is specifically “etcd is the billboard, independent of Kubernetes”, use a
**single billboard service** rather than letting every component open an etcd client:

- the service owns all writes, CAS/revision, leases, tombstone retention and settlement
  immutability;
- components read/watch through a small gRPC/HTTP stream or a generated client;
- etcd keys are the layout in §6;
- Kubernetes still uses CRDs as the source of desired state; the service projects them into etcd
  (or the CRD store is the source of truth and etcd is a compatibility projection).

Why this is not the default:

- it duplicates the API server's watch/RBAC/admission/audit/backup model;
- direct etcd writers bypass validation and can corrupt the registry;
- a second HA data plane (etcd quorum, TLS, compaction/defrag, backup) must be operated;
- the current rule — no component connects to etcd directly — is deliberate and already gives us
  the consensus and watch semantics we need.

A direct etcd billboard is only justified for non-Kubernetes deployments that cannot run an API
server. For those, prefer the same `LiveContract` JSON over NATS (as `MARKET_DATA_DISCOVERY.md`
already does) or a small billboard service, not direct clients in every process.

---

## 10. Rollout plan

| Phase | Scope | Acceptance |
|---|---|---|
| **B0** | Publish this design, fix the `ETCD_STORAGE.md` inventory and document current spot/perp/options registration | docs reviewed; key map matches live CRDs |
| **B1** | Add `LiveContract` CRD as a read-only projection (operator writes) | spot/perp/option contracts appear with terms/engine/feed/ledger/phase; no consumer changes |
| **B2** | Market data and BFF read the projection; add spot/perp `MarketDataRegistration` (**done #53b, 2026-12-13**) | new spot/perp contract appears without a feed/BFF rollout; feed-ready gate holds |
| **B3** (done #53c, 2026-12-14) | Group/chain revision and phase in the projection; terminal/workers consume it | 500-strike chain refresh only on group revision; close-only/settling visible everywhere |
| **B4** (done #53d, 2026-12-14) | Settlement/expiry block, tombstones and revision gates | restart at every phase; no new risk after close-only; settlement immutable |
| **B5** | Optional direct-etcd billboard service for non-Kubernetes | same JSON contract; no component has an etcd client |

Regression tests: duplicate contract/registration, conflicting metadata, revision rollback,
watch reconnect/re-list, stale risk, missing feed, missing ledger contract, expiry at every phase,
and a direct-etcd service failover (B5 only).

---

## 11. Open questions

1. **One `LiveContract` per contract vs one catalog per cell.** One object per contract avoids the
   1.5 MiB etcd value limit and lets watchers filter; a catalog needs pagination.
2. **CRD vs read-model service.** A CRD is natively watchable and auditable; a service can join
   ledger state more eagerly but adds an API. Recommendation: CRD projection first.
3. **Where settlement facts are written.** The ledger is authoritative; the billboard should copy
   the immutable record rather than become a second authority.
4. **Spot/perp feed registration (resolved #53b).** Reuses `MarketDataRegistration` exactly; the
   registration, engine publisher args and `LiveContract.feed` share one derivation.
5. **Bare-metal registry.** Reuse the same JSON on NATS/file; add etcd only if there is a real
   non-Kubernetes etcd deployment.
6. **Retention.** How long to keep tombstones/settlement blocks (proposal: contract history for the
   product retention window, settlement forever).
7. **Multi-cell.** The key/document has `cell`; cross-cell routing stays in `SymbolRoute`/the D21
   router, not in the billboard.
8. **Security.** Components get read-only RBAC; only the operator/projector writes. A direct etcd
   service needs mTLS and an audit log.

---

## 12. How to inspect the current (federated) billboard

```sh
kubectl -n match-eu-1 get tradingsymbols,symboldeployments,symbolroutes
kubectl -n match-eu-1 get ledger-services,perp-ledger-services,option-ledger-services
kubectl -n match-eu-1 get optionunderlyings,optionexpiries,optionseries,optionsriskpolicies
kubectl -n match-eu-1 get marketdataregistrations
kubectl -n match-eu-1 get ordersystems,tradingterminals
kubectl -n match-eu-1 get option-ledgerservices options-qqq -o jsonpath='{.status.listings}'
```

For the etcd key map and the no-direct-etcd rule see [`ETCD_STORAGE.md`](./ETCD_STORAGE.md). For
the feed registration protocol see [`MARKET_DATA_DISCOVERY.md`](./MARKET_DATA_DISCOVERY.md).
