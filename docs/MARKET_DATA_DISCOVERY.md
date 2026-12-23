# Market-data dynamic symbol discovery

**Status:** D0–D3 implemented (2026-12-09) in `market_data_system`: registration model/validation,
watched-file, NATS and Kubernetes `MarketDataRegistration` transports, a mutable symbol runtime with
live feeds/WebSocket streams, dynamic TDengine history with per-symbol add/release, `/info`,
`/ready`, `/metrics` and `/discovery/status`, the `market-data-register` supervisor gate and a
manager-console live-symbol view. **#53b (2026-12-13)** extends the operator-written registration to
spot and perpetual symbols and makes a discovery-enabled `MarketDataService` discovery-first: the
Deployment no longer bakes `--symbol`/feed coordinates, so a new spot/perp contract appears without
a market-data rollout. The registration, the engine publisher args and the `LiveContract.feed`
block now share one derivation (`k8s_control_plane/src/feed.rs`); a discovered perpetual symbol's
mark source waits for the symbol runtime instead of being dropped at startup. The production
Kubernetes path stores registrations as CRs in etcd and reads them through the API server. **D4 is
complete (2026-12-14):** the per-replica `readyQuorum` gate, writer-only `history_ready` ack,
atomic local snapshot, JetStream KV registry, generic per-pod feed gate and multi-replica
restart/lease-failover soak are landed.

**Related designs:** [`MARKET_DATA_PLAN.md`](./MARKET_DATA_PLAN.md) (feed egress),
[`MARKET_DATA_WEBSOCKET.md`](./MARKET_DATA_WEBSOCKET.md) (service and WS hub),
[`HISTORICAL_BARS.md`](./HISTORICAL_BARS.md) (TDengine history),
[`CONTRACT_BILLBOARD.md`](./CONTRACT_BILLBOARD.md) (the normalized live-contract billboard this
feed registration is one projection of),
[`options/OPTIONS_SYSTEM_DESIGN.md`](./options/OPTIONS_SYSTEM_DESIGN.md) (contract-family
supervisor).

---

## 1. Problem

`market_data_system` currently treats its symbol list as immutable:

- `--symbol name:id:base:quote` is required at least once; `--nats-subject-prefix`,
  `--nats-stream-base`, `--aeron-channel` and `--market-data-log` are positional per symbol.
- `start_with_snapshot_requesters` validates an exact symbol/source pairing
  (`validate_feed_sources`), builds one `Feed` and one `SymbolRuntime` per symbol, and stores them
  in `AppState.symbols: Arc<HashMap<...>>`.
- `HistoryRuntime::start` seeds every builder, cursor, spool replay and per-symbol Lease from the
  same static slice.
- `/info`, `/ready`, `/history/status`, `/metrics` and `/klines` read `config.symbols` or the
  immutable map.
- The Kubernetes renderer bakes the active symbol list and feed coordinates into the Deployment
  args. A new `SymbolShard`/contract therefore requires a market-data rollout, and a contract that
  is listed and starts trading between the rollout and readiness loses its first trades,
  depth updates and bars.

Option chains make this worse: one underlying/expiry family can add tens of strikes at once, and
expiries roll continuously. Restarting the shared market-data tier for each listing is neither
fast nor safe.

### 1.1 Relationship to the contract billboard

Market-data discovery is the **feed slice** of the live-contract billboard, not the whole billboard.
The registration now covers all three products:

| Product | Contract/terms source | Feed registration | Room to automate |
|---|---|---|---|
| Spot | `TradingSymbol` + `SymbolDeployment` + `LedgerService` | one `MarketDataRegistration` per shard deployment (implemented #53b) | extend the same document/readiness gate to grouping/phase |
| Perpetual | `TradingSymbol` + `SymbolDeployment` + `PerpLedgerService.markets` | one registration per instrument (implemented #53b) | extend the same document/readiness gate to grouping/phase |
| Options | `OptionUnderlying`/`OptionExpiry`/`OptionSeries` + `OptionLedgerService` + options-ledger contract | one registration per contract (implemented) | extend the same document/readiness gate to grouping/phase |

The normalized `LiveContract` projection (terms, engine, feed, ledger, risk, grouping, phase and
settlement) and the etcd/vs API-server trade-off are in
[`CONTRACT_BILLBOARD.md`](./CONTRACT_BILLBOARD.md). The discovery document below remains the
authoritative feed-registration protocol; the billboard references its registration and adds the
non-feed facts.

## 2. Goals and non-goals

**Goals**

- Detect a new engine/contract at runtime and start its feed, WebSocket streams and history
  writer without restarting the service.
- Publish `@depth`, `@trade`, `@bookTicker`, `@kline_*`, chain/mark views and TDengine bars for the
  new symbol from its first trade.
- Keep static `--symbol` configuration as a bootstrap/compatibility path; discovery is additive.
- Reconcile restart, re-registration, duplicate/conflicting metadata and retirement/expiry.
- Keep exactly one history writer per symbol (the existing per-symbol Lease contract).
- Make discovery **off the matching path** and fail closed only for the new symbol, never for the
  whole service.

**Non-goals**

- Backfilling trades that happened before the symbol was discovered. The registration-before-
  trading gate prevents that window (see §5); the engine's periodic reset snapshot can repair the
  book image but cannot reconstruct historical trades.
- Changing matching-engine state, wire/snapshot versions or the one-symbol-per-engine model.
- Replacing the control-plane/options-ledger contract registry. Discovery only advertises feed and
  display metadata; contract terms stay in the options ledger, and listing the contract in the
  BFF/terminal remains the control plane's job.
- Running one NATS subscription per WebSocket client. Discovery feeds the existing shared hub.

## 3. Registration document

The unit of discovery is an immutable, versioned JSON document. The same shape is used for the
NATS announcement, a file-based bootstrap and a Kubernetes-derived adapter.

```json
{
  "schema": 1,
  "kind": "register",
  "registration_id": "me-options-btcusdt-261225-100000-c",
  "generation": 1,
  "cell": "match-eu-1",
  "family": "btcusdt-261225",
  "product": "option",
  "symbol": "btcusdt-261225-100000-c",
  "symbol_id": 101,
  "base_asset": "BTC",
  "quote_asset": "USDT",
  "price_decimals": 5,
  "price_tick": "0.00001",
  "quantity_decimals": 2,
  "quantity_step": "0.01",
  "feed": {
    "transport": "nats",
    "subject_prefix": "md.match-eu-1.btc",
    "stream_base": 2011,
    "wire_version": 7,
    "snapshot_every_ms": 1000
  },
  "engine": {
    "engine_id": "me-btcusdt-261225-100000-c",
    "http_addr": "127.0.0.1:21011",
    "grpc_addr": "127.0.0.1:22011",
    "release": "matchengine-2026-12-09"
  },
  "contract": {
    "underlying": "BTC",
    "expiry_ts": 1798761600000,
    "strike": "100000",
    "right": "call",
    "multiplier": "1",
    "settlement_style": "cash",
    "phase": "trading",
    "chain_revision": 42
  },
  "heartbeat_ms": 1000,
  "started_at_ms": 1765296000000
}
```

| Field | Required | Meaning |
|---|---|---|
| `schema` | yes | Document schema; unsupported versions are quarantined |
| `kind` | yes | `register`, `heartbeat` or `retire` |
| `registration_id` | yes | Stable engine/target identity; never reused for another symbol |
| `generation` | yes | Increments when the engine data directory/sequence space is reset; a new generation resets shadow state and bars |
| `cell`, `family`, `product` | yes | Scope and grouping (`spot`, `perp`, `option`) |
| `symbol`, `symbol_id` | yes | Feed/topic symbol and engine `symbol_id`; unique within a cell. `symbol_id` is opaque and must not be compared with the options contract id |
| `target_id`, `contract_id`, `market_data_symbol`, `api_symbol` | no | Canonical identity metadata (#63g): internal BFF target id, options-ledger contract id, explicit feed/topic alias and the public exchangeInfo symbol. Additive and mutable on a same-generation refresh; `/info` and `/discovery/status` expose them (and `/info` keeps `symbol` as the stream key, with `marketDataSymbol` mirroring it and `apiSymbol` mapping to exchangeInfo) |
| `base_asset`, `quote_asset` | yes | Fee/display metadata; must match `ConfigureSymbol` |
| `price_decimals`, `price_tick` | no | Display/tick precision for charts and clients (the operator renders them from the billboard `LiveContract.terms.priceDecimals`/`tick`, which project from `TradingSymbol`/`OptionSeries`; the order-system target catalog carries the same values). Additive and mutable on a same-generation refresh; `/info` exposes the same fields, so chart axes and the terminal Mark/Index strip use the symbol's configured accuracy instead of an observed-sample or fixed 2-decimal default |
| `quantity_decimals`, `quantity_step` | no | Base/contract quantity display precision and lot/step (the operator renders them from the billboard `LiveContract.terms.quantityDecimals`/`lot`, projected from `TradingSymbol.baseLot` or `OptionSeries.qtyStep`). Additive and mutable like the price fields; `/info` and the order-system target catalog expose them so order-book size, tape quantity and trade tables use the same precision as the engine |
| `quote_decimals` | no | Quote/notional display precision; additive and mutable like the price fields |
| `feed.transport` | yes | `nats` or `aeron` |
| `feed.subject_prefix`, `feed.stream_base` | NATS | Exact publisher prefix and first stream id (source subscribes to the symbol's stream range) |
| `feed.channel` | Aeron | Multicast channel or IPC path |
| `feed.wire_version` | yes | Must equal the service's compiled market-data wire version |
| `feed.snapshot_every_ms` | no | Expected reset cadence; readiness uses it to bound the first snapshot |
| `engine.*` | no | Admin/readiness links, never used for writes |
| `contract` | option | Display/chain metadata; the options ledger remains authoritative. `phase`/`chain_revision` are mutable LiveContract status (see below) |
| `heartbeat_ms` | yes | Announcer cadence; service TTL is derived from it |

**Validation rules (fail closed per document):**

- schema supported, `kind` known, document ≤ 64 KiB, valid UTF-8/JSON;
- `symbol` matches `[a-z0-9][a-z0-9_-]{0,63}`, is unique and does not collide with another symbol
  after TDengine table sanitization (`-` → `_`);
- `symbol_id > 0`, unique within the cell, and not already owned by a different `registration_id`;
- two NATS registrations on the same `subject_prefix` must not use overlapping stream ranges
  (each symbol now gets an eight-id stride inside its feed group);
- `base_asset`/`quote_asset` non-empty and stable for the registration generation;
- optional `price_decimals` is `0..=18` and optional `price_tick` parses as a positive decimal;
- optional `quantity_decimals` is `0..=18` and optional `quantity_step` parses as a positive decimal;
- optional `quote_decimals` is `0..=18`;
- `feed.transport` supported by this build (`aeron` requires the feature);
- NATS prefix tokens are non-empty ASCII alphanumerics/`_`/`-`; the seven-subject range does not
  overlap another live symbol's range on the same prefix; wire version matches;
- `registration_id` and `generation` are stable; changing symbol identity or feed coordinates
  requires `retire` + a new registration (a new contract is a new ID);
- option contract *terms* (`underlying`, `expiry_ts`, `strike`, `right`, `multiplier`,
  `settlement_style`) are immutable per generation; `phase` and `chain_revision` are mutable
  lifecycle status and a same-generation re-announcement updates the live document in place (no
  feed restart), so a ledger close-only/settling transition reaches `!optionSymbol`,
  `/discovery/status` and `/info` (#53c);
- option contracts require non-empty `underlying`, `expiry_ts`, `strike`, `right` and `multiplier`;
- one live registration per `symbol`, `symbol_id` and `registration_id`.

A rejected document is quarantined with a reason and a metric; it never creates a partial runtime
or partially updates an existing one. Validation, conflict, identity and symbol-limit failures are
**non-retryable** and require a corrected document (or `retire` + a new registration). Transient
dependency failures — source creation or feed start (`admin.add`, for example TDengine/history
materialization or an unavailable feed) — are **retryable**: the document is retained with
`retryable: true`, `attempts`, `first_seen_ms`, `ts_ms` and `next_retry_ms`, and the controller
retries it on the normal 100 ms tick with exponential backoff from `--discovery-retry-ms`
(default 500 ms) to `--discovery-retry-max-ms` (default 30000 ms). A successful retry removes the
quarantine, increments `counters.retry_attempts_total` on each attempt and
`counters.quarantine_recovered_total` on recovery, and emits the normal status transition.
Re-announcements that arrive before the backoff deadline refresh the document without hammering
the dependency; removal from an authoritative file/Kubernetes/NATS-KV set drops its quarantine
record. A sticky feed-level semantic identity violation is mirrored into discovery state as
`quarantined` with its `quarantine_reason`, and clears when the symbol is retired or replaced by a
new generation.

## 4. Discovery transports

Three transports share one registration document and one reconcile loop:

- **Kubernetes `MarketDataRegistration` CRs (default in Kubernetes, etcd-backed).** The service
  lists the CRs read-only through the API server; the controller/operations plan owns writes. This
  is the production path and the one the operations plan reuses.
- **NATS announcements** for bare metal and non-Kubernetes deployments, where no API server exists.
- **A watched JSON file** for demos, tests and manually started engines.

### 3.1 Price and quantity precision on the wire and in history

The registration precision fields are display metadata only: prices and
quantities on the engine wire, JSON payloads, `price_ticks`/`bars_*` and
`GET /klines` stay 18-scale `Fixed` values (exact decimal strings; TDengine
stores `DECIMAL(38,18)` and reads `CAST(... AS VARCHAR)`). Chart clients should
use `price_tick` (fraction digits, e.g. `0.00001` → 5) or `price_decimals` to
configure the axis/price formatter; order-book size, tape quantity and order
tables should use `quantity_step` (e.g. `0.01` → 2) or `quantity_decimals`.
A missing field falls back to the observed decimal digits and then the legacy
defaults. This keeps one symbol's price, base quantity and quote values on the
same advertised precision across REST, WebSocket, history and the terminal.

### 4.1 Kubernetes registrations (etcd-backed, default in Kubernetes)

One `MarketDataRegistration` CR per engine/contract in the target namespace. Kubernetes stores the
object in etcd; the market-data service never contacts etcd directly (matching the control-plane
rule that desired state goes through the API server) and needs only `get`/`list`/`watch` on
`marketdataregistrations.matching.io`.

```yaml
apiVersion: matching.io/v1
kind: MarketDataRegistration
metadata:
  name: me-options-btcusdt-261225-100000-c
  namespace: match-eu-1
spec:
  schema: 1
  generation: 1
  cell: match-eu-1
  family: btcusdt-261225
  product: option
  symbol: btcusdt-261225-100000-c
  symbol_id: 101
  base_asset: BTC
  quote_asset: USDT
  feed:
    transport: nats
    subject_prefix: md.match-eu-1.btc
    stream_base: 2011
    wire_version: 7
  contract:
    underlying: BTC
    expiry_ts: 1798761600000
    strike: "100000"
    right: call
    multiplier: "1"
    settlement_style: cash
```

`kind`, `registration_id` (defaults to `metadata.name`), `schema`, `generation` and `heartbeat_ms`
have defaults. A CR that exists is live; deleting it retires the symbol and the service reports the
retired identity through `/discovery/status` (and the optional NATS status subject). The list is
re-read every `--discovery-k8s-poll-ms` (default 2 s), which tolerates `kubectl`/GitOps writers and
avoids a long-lived watch cache in the data plane.

Flags: `--discovery-k8s`, `--discovery-k8s-api`, `--discovery-k8s-namespace`,
`--discovery-k8s-poll-ms`, `--discovery-k8s-token-file`, `--discovery-k8s-ca-file`,
`--discovery-k8s-selector` and `--discovery-cell`. In-cluster defaults use the mounted
service-account token and CA. `MarketDataService.spec.discovery.k8s` renders the flags, mounts the
`match-marketdata` token and renders the read-only Role/RoleBinding plus the API-server egress rule;
`deploy/crds.yaml` defines the CRD.

### 4.2 NATS announcements and the JetStream KV registry (bare metal and non-Kubernetes)

NATS is the canonical feed metadata bus and is available on the Profile N path. The three-pod lab
cluster now enables JetStream, so non-Kubernetes deployments have a durable registry choice:

| Mode | Flags | Semantics |
|---|---|---|
| Announce/probe | `--discovery-nats-url` | Soft-state Core NATS; registrations expire on `--discovery-ttl-ms` unless the announcer republishes. |
| Durable KV | `--discovery-nats-kv-url` + `--discovery-nats-kv-bucket` | JetStream KV is authoritative; entries survive service/NATS restarts until deleted. The announce/probe bus is not started. |

`--discovery-nats-kv-url` defaults to `--discovery-nats-url`, and
`--discovery-nats-kv-replicas` (default 1, use 3 on the three-pod cluster) applies only when this
process creates the bucket. KV and the file/Kubernetes registries are mutually exclusive because
they are all authoritative sets. A service restart reloads every key and then watches from the
stream revision captured before the reload, so a delete during a short outage cannot leave a ghost
symbol. Registry keys are `<cell>.<symbol>` and values are the same `RegistrationDoc` JSON; the
service filters by its `--discovery-cell`.

`market-data-register --nats-url … --nats-kv-bucket …` writes/deletes the same key instead of a
`MarketDataRegistration` CR, then runs the same per-replica ready gate. The bucket is created with
`--nats-kv-replicas` when missing. The KV watcher coalesces a full-set reconcile for 100 ms, so a
large batch is one controller update; it also publishes the existing
`md.discovery.<cell>.status.<symbol>` acknowledgements.

Detection is event-driven: the service does not scan ports, processes or the Kubernetes API by
default. It detects a new engine when its lifecycle owner announces it or writes the KV key, and
recovers a missed announcement by probing. A manually started engine can use the file adapter or
the `market-data-register` CLI.

| Subject | Direction | Purpose |
|---|---|---|
| `md.discovery.<cell>.announce` | announcer → service | `register`, periodic `heartbeat`, `retire` |
| `md.discovery.<cell>.probe` | service → announcers | Ask every live announcer to republish; replies use the NATS reply subject |
| `md.discovery.<cell>.status.<symbol>` | service → announcer | Per-instance `subscribed`/`ready`/`stale`/`retired` acknowledgement |

- The announcer publishes `register` immediately, then `heartbeat` every `heartbeat_ms` (default
  1 s). A service keeps a registration live while the last message is younger than
  `--discovery-ttl-ms` (default `3 × heartbeat`).
- Because Core NATS is at-most-once, the service probes on startup and every
  `--discovery-probe-ms` (default 5 s while the live set is small, backing off to 30 s), and the
  announcer republishes on `probe`. This recovers a missed initial announcement and a service
  restart without a durable registry.
- A new NATS source sends its `<prefix>.snapshot.request` immediately after subscribing, so
  `ready` does not wait for the periodic snapshot cadence. `snapshot_every_ms` bounds the fallback
  when the request or the first reset is lost.
- A local persisted snapshot (`--discovery-state <file>`) is implemented: the controller writes
  the accepted registration set atomically and preloads it before transports connect, then
  reconciles with the probe. It shortens the window where a restarted replica does not know a
  symbol; heartbeats/K8s/file/KV registration remain the authority. The snapshot is rewritten at
  most once per second and retired identities are omitted.
- Production uses NATS accounts: announcers may publish only `announce`; only market-data may
  publish `status`; the data subjects are separate from the discovery subjects. A KV writer needs
  publish permission on `$KV.<bucket>.>` and the service needs consume permission for the
  bucket's stream.

### 4.3 File/static bootstrap (bare metal and tests)

`--discovery-file <path>` reads a JSON array of registration documents and watches the file for
changes (or reloads on `SIGHUP`). This makes the feature testable without NATS and gives the
single-host demo a simple control surface. Static `--symbol` entries are still accepted and are
treated as pre-registered documents with `generation: 1` and an implicit NATS/Aeron source from
the existing flags.

### 4.4 Who announces

The process that owns the engine lifecycle publishes the document; the matching engine itself is
not modified for V1:

- in Kubernetes, the operator creates a `MarketDataRegistration` CR for each option contract, and
  one per active spot/perpetual engine deployment (rendered with the shard, applied before the
  engine StatefulSet);
- a discovery-enabled `MarketDataService` does not render static `--symbol`/feed args; the
  registrations are the symbol source. A service without `discovery.k8s` keeps the static
  compatibility path;
- a standalone engine uses the watched file or a small sidecar/CLI (`market-data-register`).

The service reports `subscribed`/`ready`/`stale`/`retired` in `/discovery/status` and on the NATS
status subject. Writing the acknowledgement back to CR `.status` needs update permission and is a
follow-up; the supervisor polls `/discovery/status` through the `market-data-register` gate or the
manager console (`GET /api/v1/market-data-services/{name}/symbols`). The supervisor enables a
contract target only after `ready` (and `history_ready` when history is required), so "matching
changes stay rare" holds: discovery is a supervisor/control-plane concern, not a new engine state
machine.

## 5. Ordering: register before the first trade

```text
control plane / supervisor          market-data service
        │                                  │
        │ 1. allocate contract/symbol_id   │
        │    + feed prefix/base            │
        │ 2. start/init engine             │
        │ 3. ConfigureSymbol               │
        │                                  │
        │ 4. REGISTER (retry until ack) ──►│ 5. validate, create runtime,
        │                                  │    subscribe, elect history writer
        │◄──────── 6. READY {instance} ────│    after the first reset snapshot
        │                                  │
        │ 7. enable ledger/BFF target      │
        │ 8. first order can trade         │
```

1. The supervisor allocates the contract, `symbol`/`symbol_id` and feed coordinates and starts the
   engine process/group.
2. It initializes the Raft group and applies `ConfigureSymbol`, then waits for `/ready` and
   `/pretrade/status`.
3. It publishes `register` and keeps heartbeating.
4. Each market-data instance reconciles the document: validates it, creates the symbol runtime,
   starts the feed source and snapshot requester, adds the WebSocket catalogue entry, and (if it
   wins the per-symbol Lease) creates the TDengine child tables and history builder.
5. The instance publishes `ready` only after the source subscribed **and** the first reset
   snapshot/BBO was accepted, so the cache is not empty when clients arrive. When history is
   enabled, `ready` also reports `history_ready`: a read-only instance acks `false`, and the
   supervisor waits for one instance that owns (or observes) the writer Lease. Without that ack
   the contract would trade without bars. `subscribed` is an earlier, weaker acknowledgement.
6. The supervisor enables the contract target in the options ledger/BFF only after the configured
   replica quorum reports `ready` (and one writer reports `history_ready` when history is enabled).
   If no acknowledgement arrives within `--market-data-ready-timeout`, the contract stays disabled
   and raises an alert. This fail-closed
   choice is safe for a new, illiquid contract and guarantees that its first trade, depth change
   and bar are captured.
7. On expiry/settlement, the supervisor publishes `retire`, waits for the service to stop the live
   feed, and then drains/stops the engine. TDengine history remains queryable.

If the operator explicitly overrides the readiness gate, the service still starts from the first
observed frame and records a `history_start` boundary; it does not fabricate earlier data.

## 6. Reconcile loop in the market-data service

A single discovery controller serializes changes; feed tasks never mutate the symbol map.

### 6.1 State

```rust
struct Registration {
    doc: RegistrationDoc,
    last_seen: Instant,
    state: SymbolState,        // Subscribed | Ready | Stale | Retired
    source: Option<SourceHandle>,
}

struct SymbolRuntime {
    spec: SymbolSpec,
    shared: Arc<Mutex<SharedState>>,
    snapshot_requester: Option<SnapshotRequester>,
    registration: Option<RegistrationMeta>,
    state: SymbolState,
}
```

- `AppState.symbols` becomes `Arc<RwLock<HashMap<String, Arc<SymbolRuntime>>>>` with a parallel
  `by_id` map (or one `ArcSwap` snapshot). WebSocket subscribe takes a read lock only long enough
  to clone the runtime; the feed path keeps its `Arc`.
- The shared `configured_symbol_ids` set becomes mutable (`Arc<RwLock<HashSet<u32>>>` or
  `ArcSwap<HashSet<u32>>`) so a new symbol on a shared Aeron channel is ignored by other feeds
  instead of being reported as a semantic error.
- The hub's `Registry` already keys subscriptions by `<symbol>@<stream>`; adding a runtime makes
  the name resolvable without rebuilding the hub.

### 6.2 Add

1. Validate against static config and the live map. A matching static entry is upgraded with the
   registration metadata; a conflicting one is quarantined.
2. Create `SharedState` and the symbol runtime; build the source:
   - NATS: `NatsSpec { url, subject_prefix, stream_base }`; prefer exact subscriptions to the
     seven `prefix.<base..base+6>` subjects (the current wildcard `<prefix>.*` plus stream-range
     filtering stays as a compatibility fallback for shared feed groups);
   - Aeron: `AeronSpec { channel, stream_base, dir, embedded }` (feature-gated).
3. Spawn the feed with the new runtime's `Arc`s; insert into `symbols`/`by_id`; add the ID to the
   shared configured set.
4. Update `/info`, `/ready`, `/metrics` and the chain catalogue; publish `subscribed`, then
   `ready` after the reset snapshot.
5. History: send `HistoryControl::AddSymbol(spec)` to the writer. The writer ensures the child
   tables (or verifies them when `auto_create=false`), acquires the per-symbol Lease, seeds the
   `Builder`/cursor/watermark from `bar_state` and the spool, then taps live trades. A read-only
   instance skips the writer and only records the symbol in its query catalogue.

### 6.3 Heartbeat and update

- A heartbeat refreshes `last_seen`; it does not rebuild the runtime.
- Identity/feed changes (`symbol`, `symbol_id`, base/quote, prefix, stream base, wire version,
  generation) require `retire` + a new `register`. A changed `generation` resets the shadow state,
  seen/dedupe watermarks and bar cursors after the old feed is drained.
- A newer `generation` with the same identity is accepted only after the old source is stopped, so
  two generations cannot interleave frames.

### 6.4 Stale and retire

| Condition | Action |
|---|---|
| No heartbeat for `ttl` | Mark `stale`; keep the last cache and history; publish `stale`; do not fail the process |
| Stale for `--discovery-grace-ms` | Stop the feed, release the history Lease after a final flush, keep the symbol in the history/query catalogue; live WS subscriptions receive a `status` notice |
| Explicit `retire` | Drain the feed, flush/seal bars, release the Lease, mark `retired`; `/klines` and `/bars` still serve history |
| Re-register after stale/retire | Reuse the runtime, restart the source, reset watermarks only if `generation` changed; the engine's reset snapshot repairs depth |

Stopping a discovered feed is a controlled drain: the per-symbol `TaskGuard` is disarmed before the
stop, so removing/rotating one contract never fails the whole market-data process. An unexpected
source end without a stop still fails closed. The S4 add/remove drill found and fixed this bug.

Retired contracts stay in the read model for the documented retention period (at least the
options expiry/settlement audit window). Live `@depth`/`@trade` subscriptions for a retired symbol
are rejected with a clear `retired symbol` error; historical `@kline`/`/klines` remain available.

Retirement releases the resident per-symbol runtime rather than keeping one task per historical
chain: the disarmed feed task removes its `TaskHealth` entry, its global-stop forwarder task is
aborted, the writer drops its pending/spool-writer/fence/retry-blocked/merge-lock/status entries
and the tap-loss attribution, and the options lifecycle/mark caches prune last-value replay groups
for expired dates. Discovery keeps only bounded identity tombstones (`10 min`, at most `1024`)
so stale documents cannot rebind a retired registration; `/discovery/status` hides expired
tombstones. Durable TDengine bars and the lightweight history query catalogue remain queryable;
no feed, task, spool file or per-contract replay buffer is retained for a closed chain.

### 6.5 Concurrency and shutdown

- One reconcile task owns add/remove/stale transitions; it awaits each runtime's start/stop before
  acknowledging.
- Feed tasks use per-symbol cancellation tokens and the existing drop guards; a stuck feed cannot
  block another symbol.
- Service shutdown stops discovery, cancels every dynamic source, flushes/seals history and
  releases Leases through the existing stop channel.

## 7. History and read model

The history writer starts with the static symbols and is extended at runtime through the same
control channel that owns add/remove.

- `HistoryRuntime::start` seeds the static symbols and spawns the writer with a control channel:
  `AddSymbol { spec, shared, owns }` and `RemoveSymbol { symbol }`.
- `AddSymbol` is idempotent: it validates the symbol, ensures the `bars_1s`/`bars_1m`/`bars_5m`
  child tables, loads `bar_state`/gaps/revision, seeds the builder and cursors, and registers
  `HistorySymbolStatus`. The feed's `SharedState` is handed to the writer so subscribe-time replays
  see the same shadow state. A symbol that already has durable rows starts from its durable cursor
  and records an open `bar_gaps` notice for the discovery window; a brand-new contract starts empty.
- `RemoveSymbol` flushes pending rows, checkpoints `bar_state`, then drops the live builder,
  persisted cursors, fence/retry/blocked-window maps, merge lock, spool writer handle and history
  status/tap-loss entries, and releases the per-symbol Lease. Durable bars and the symbol's
  catalogue spec stay queryable. This path is implemented.
- Writer election uses the existing per-symbol Lease (`<prefix>-<symbol>`). The global terminal
  service may be configured as a dynamic writer (`--history-dynamic-writer`) when no per-symbol
  fast service exists; otherwise the fast service keeps ownership. Exactly one writer wins.
- `/klines`, `/bars` and `/history/status` resolve a symbol from the **history catalogue** (static
  + discovered + retired), not only `config.symbols`. A retired symbol remains queryable until its
  TDengine retention expires.
- A new symbol has no rows until its first trade; `/klines` returns an empty dense array, not an
  error. The service records the first observed sequence/watermark as the history start boundary.
- Late/out-of-order discovery during an active stream is a history gap: the writer records an open
  `bar_gaps` notice rather than silently claiming finality.

## 8. API and observability

- `GET /info` returns static and discovered symbols with `registration`, `state`, `discovered`,
  `history_ready`, feed identity (`symbol` = stream key, `marketDataSymbol`, `targetId`,
  `apiSymbol`, `contractId`), flat option terms (`underlying`, `expiryDate`, `strikePrice`, `side`,
  `multiplier`, `phase`, `chainRevision`) and precision in both camelCase
  (`priceDecimals`/`priceTick`/`quantityDecimals`/`quantityStep`/`quoteDecimals`) and legacy
  snake_case (`price_decimals`, …); feed coordinates and the full registration document are in
  `/discovery/status`. The `streams` list stays global. `symbol_id` is opaque and must not be
  compared with `contractId`. Precision fields are `null` for a static `--symbol` without
  registration metadata; chart/order-book clients fall back to the observed digits and then the
  legacy defaults.
- `GET /ready` keeps failing only for configured symbols; a discovered symbol that is stale or
  waiting for its first snapshot is reported per symbol and does not take down the process.
  A discovery-only deployment is ready when the discovery transport is connected and at least one
  registration is accepted (or the static set is ready). Per-symbol entries carry `quarantined` and
  `quarantine_reason`; a quarantined registration that has no runtime yet is emitted as a
  `state: "quarantined"` placeholder so the symbol is visible in the readiness map, and the payload
  includes `discovery.quarantined`, `discovery.quarantine_recovered_total` and the
  `quarantined` record list (reason, attempts, retryability, `next_retry_ms`). A feed-level
  semantic error always reports `ready: false` and `quarantined: true`.
- `GET /discovery/status` reports the registry snapshot, per-symbol state, last-heartbeat age, feed
  coordinates, retired identities and active/retryable quarantine records with reasons, attempts
  and retry deadlines (`quarantined`, `quarantined_count`, `feed_quarantined_count`, plus
  `quarantined`/`quarantine_reason` on live symbols and retry/recovery counters). The manager
  console mirrors it at `GET /api/v1/market-data-services/{name}/symbols` (live symbols,
  feed-ready, history-ready and quarantined counts, quarantine reasons/attempts/retry state). The
  manager merge requires both discovery and runtime readiness, so a symbol that discovery considers
  ready but `/ready` reports quarantined is shown as quarantined and not ready, and quarantine-only
  registrations appear as their own rows.
- `GET /metrics` adds a `discovery` block: live symbols, per-state counts, active `quarantined` and
  `feed_quarantined` counts, retry/recovery counters and the registered, heartbeat, retired,
  rejected, stale and parse-error totals. The per-symbol entry carries `discovered`, `state`,
  `quarantined`, `quarantine_reason` and `registration_id`. The JSON-to-Prometheus bridge exposes
  the block (`marketdata_discovery_quarantined`, `marketdata_discovery_feed_quarantined`,
  `marketdata_discovery_retry_attempts_total`, `marketdata_discovery_quarantine_recovered_total`);
  the named series above are the target contract for a native exporter and
  `MarketDataDiscoveryQuarantined`/`MarketDataFeedQuarantined` alert on them.
- Logs include `symbol`, `registration_id`, `generation`, `cell` and the reject reason; never log
  the full document at info level.

## 9. Failure model

| Failure | Behaviour |
|---|---|
| Initial announcement lost | Startup probe + periodic re-probe; announcer republishes on probe |
| Market-data restart | Probe/heartbeat rebuild; optional state file shortens the window; first reset snapshot repairs the book |
| Engine restart, same data dir | Heartbeat resumes; same generation; source reconnects; sequence continues |
| Engine data dir reset | Announcer increments `generation`; service drains the old source and resets shadow/bar state; a new history boundary is recorded |
| Duplicate `symbol`/`symbol_id` | Second document quarantined; first live registration wins; alert |
| Conflicting metadata | Quarantine the update; require `retire` + new registration; no partial mutation |
| Wire version mismatch | Quarantine the symbol with a clear reason; `/ready` reports it; no decode |
| NATS outage | Discovery stops; existing feeds also stale; reconnect + probe recovers; no new symbols |
| NATS slow consumer | Existing typed source-loss path stales the book and requests a snapshot; discovery is unaffected |
| No `ready` within timeout | Contract target stays disabled; alert; operator may override explicitly |
| Retire during an active page | Feed stops; open bars seal; history query remains; live subscriptions get a status/close |
| History Lease held by a dead writer | Lease expiry, then a surviving candidate acquires and replays its spool |
| Discovery document flood | `--max-discovered-symbols` and a per-interval rate limit; excess quarantined |
| TDengine/feed unavailable at feed start | Retryable quarantine with exponential backoff (`--discovery-retry-ms`..`--discovery-retry-max-ms`); controller retries, auto-clears on success, increments recovery counters; `/ready`, `/discovery/status`, manager and alerts agree on the quarantined symbol |
| Feed semantic identity violation | Sticky `quarantined` state with reason in `/ready` and `/discovery/status`; clears on retire/new generation |

## 10. Rollout and compatibility

1. **Phase D0 — model and probe (implemented, 2026-12-09).** Document, validation, NATS
   announce/probe/status, the watched file and Kubernetes `MarketDataRegistration` CRs, and
   `/discovery/status`. Static behavior is unchanged when discovery is off.
2. **Phase D1 — dynamic live symbols (implemented, 2026-12-09).** Mutable symbol map, runtime
   creation, NATS/Aeron source, WS catalogue, `/info`/`/ready`/`/metrics`. A discovered symbol
   serves depth/trades/BBO. Dynamic history (D2) extends the writer below.
3. **Phase D2 — dynamic history (implemented, 2026-12-09).** `HistoryControl::AddSymbol/RemoveSymbol`,
   child-table creation, per-symbol Lease add/release, the history catalogue and retired-symbol
   reads (`/klines`/`/bars` resolve discovered and retired symbols).
4. **Phase D3 — supervisor gate (implemented, 2026-12-09).** `market-data-register` writes the CR
   (or reports it) and polls every configured market-data instance until `ready`/`history_ready`,
   then the caller enables the ledger/BFF target; `--retire` deletes and waits for retirement. The
   manager console exposes the same live view at
   `GET /api/v1/market-data-services/{name}/symbols`. Wiring it into the options family supervisor
   is part of `#51`.
5. **Phase D4 — durability/HA (complete, 2026-12-14).** The per-replica `readyQuorum` gate, the
   writer-only `history_ready` rule, the atomic local registry snapshot, the JetStream KV registry,
   the generic per-pod feed gate and the multi-replica restart/lease-failover soak are landed.

Compatibility rules:

- Discovery off = byte-for-byte current behavior; static `--symbol` remains the only required
  configuration.
- Discovery on with zero static symbols is allowed (the current "at least one `--symbol`" check
  becomes "at least one static symbol or discovery source").
- Discovery cannot override a static symbol's identity/feed coordinates; a mismatch is a
  quarantine, not a silent replacement.
- A wire-version bump still requires a coordinated engine/service rollout; discovery does not
  relax that rule.
- The service remains stateless for WS fan-out; the only per-symbol state that matters is the
  history writer Lease.

## 11. Acceptance gates

| Gate | Evidence |
|---|---|
| Static compatibility | Discovery off: existing `cargo test`; discovery on with static symbols: `tests/discovery.rs::discovered_and_static_symbols_coexist_in_info_and_metrics` |
| Live add | `tests/discovery.rs` file and Kubernetes tests add a symbol without a restart; `/info`, `/discovery/status`, `/ready` and `@trade` are asserted |
| First trade | `tests/history.rs::discovery_file_adds_a_symbol_with_dynamic_history_and_retires_it` drives discovery → feed → TDengine → `/klines` |
| History | The same test asserts `bars_1s` rows and `/klines`; dynamic adds over durable state record an open `bar_gaps` notice (`dynamic_add_over_existing_history_records_a_discovery_gap`); lease add/release/reacquire is covered by the lease module |
| Writer election | Lease module tests cover acquire, loss, release and a replacement writer taking over; `discovery_multi_replica_restart_hands_over_the_history_lease` starts two discovery replicas, holds the writer Lease on A, shuts A down and proves B acquires the Lease and writes the next bar. |
| Restart | K8s list and file-set reconciliation re-read on process restart; `discovery_state_snapshot_preloads_before_the_transport_reconnects` proves the atomic `--discovery-state` preload; the NATS KV path reloads every key on reconnect before watching from the captured revision. |
| Conflicts | Duplicate symbol/id, wire mismatch, bad prefix, identity/feed change and stale generation are quarantined with reasons in `tests/discovery.rs` and validation unit tests |
| Quorum | `market-data-register` tests cover all/majority/any/N distinct replicas and one history writer; `operator::tests::market_data_quorum_policy_counts_distinct_replicas` covers the operator policy; `operator::tests::feed_gate_counts_ready_and_metrics_across_every_pod` and `feed_gate_uses_discovery_state_not_the_strict_heartbeat_flag` cover the generic per-pod feed gate. |
| Retire | `file_discovery_adds_serves_and_retires_a_symbol` asserts live removal, retired history and re-register; dynamic history retirement is covered in `tests/history.rs`; KV delete is exercised by `market-data-register --retire`. |
| Scale | `--max-discovered-symbols` is enforced; the manual `thousand_symbol_discovery_soak` adds and retires 1,000 symbols in one service (36 s in the lab); the manual `multi_replica_discovery_restart_soak` keeps 100 symbols live on replica A while a second replica restarts three times. |
| NATS KV | `tests/discovery.rs::nats_kv_registry_restart_and_retire` (manual, `NATS_URL`) writes a key, restarts the service, proves the key reloads and deletes it to retire the symbol. Live three-pod NATS evidence also covered an R3 KV entry from `market-data-register`. `market-data-register` unit tests cover the cell-scoped key. |
| Failure | File parse failure keeps the last set; missing CRD is reported; stale/grace retirement and history-ack refresh are unit-tested; `discovery::tests::transient_feed_start_failure_retries_and_recovers`, `feed_semantic_quarantine_is_visible_in_discovery_status_and_metrics` and `tests/discovery.rs::transient_feed_start_failure_retries_with_backoff_and_recovers` cover quarantine visibility, backoff, auto-recovery and counter increments |

## 12. Open decisions

1. **Default transport** — decided: Kubernetes uses `MarketDataRegistration` CRs; bare metal uses
   the JetStream KV bucket; the announce/probe bus remains the soft-state fallback.
2. **Ready quorum** — `all` (default) vs `majority`/`any`/N. The operator now probes every pod;
   `all` blocks a rolling restart until the replacement is ready, while `majority` tolerates one
   replica down. The target stays disabled until the configured quorum is met.
3. **History writer placement** — global dynamic writer vs one per-symbol fast service; the Lease
   makes either safe, but the default affects lab topology.
4. **Retired-symbol retention** — how long live runtimes and WS catalogue entries remain after
   expiry; TDengine retention is independent.
5. **Pre-discovery backfill** — whether an engine can replay trades from its replicated event log
   for a late subscriber; not required if the register-before-trading gate is enforced.
6. **Persisted registry** — decided: Kubernetes uses `MarketDataRegistration` CRs; bare metal uses
   the JetStream KV bucket; `--discovery-state` remains a non-authoritative local preload.

## 13. References

- [`MARKET_DATA_PLAN.md`](./MARKET_DATA_PLAN.md) — feed pipeline and transport work units.
- [`MARKET_DATA_WEBSOCKET.md`](./MARKET_DATA_WEBSOCKET.md) — service architecture, hub and
  subscription protocol.
- [`HISTORICAL_BARS.md`](./HISTORICAL_BARS.md) — TDengine schema, spool, Lease and gap rules.
- [`options/OPTIONS_SYSTEM_DESIGN.md`](./options/OPTIONS_SYSTEM_DESIGN.md) — contract-family
  supervisor and listing/expiry lifecycle.
- [`../market_data_system/README.md`](../market_data_system/README.md) — current flags and
  operational behavior.
- [`KUBERNETES_CONTROL_PLANE.md`](./KUBERNETES_CONTROL_PLANE.md) — `SymbolDeployment`,
  `MarketDataService`, feed groups and operator reconciliation.
