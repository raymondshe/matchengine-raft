# Market-data dynamic symbol discovery

**Status:** design proposal, 2026-12-09. Not implemented. The current service builds its symbol
set, feed sources, WebSocket catalogue and history writers once at startup from `--symbol`; this
document adds a runtime discovery path so a new engine/contract appears without a service restart.
The options product depends on it: the contract-family supervisor starts one unchanged engine per
contract, so the market-data service cannot be redeployed for every strike.

**Related designs:** [`MARKET_DATA_PLAN.md`](./MARKET_DATA_PLAN.md) (feed egress),
[`MARKET_DATA_WEBSOCKET.md`](./MARKET_DATA_WEBSOCKET.md) (service and WS hub),
[`HISTORICAL_BARS.md`](./HISTORICAL_BARS.md) (TDengine history),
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
    "settlement_style": "cash"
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
| `symbol`, `symbol_id` | yes | Public stream name and engine `symbol_id`; unique within a cell |
| `base_asset`, `quote_asset` | yes | Fee/display metadata; must match `ConfigureSymbol` |
| `feed.transport` | yes | `nats` or `aeron` |
| `feed.subject_prefix`, `feed.stream_base` | NATS | Exact publisher prefix and first stream id (source subscribes to the symbol's stream range) |
| `feed.channel` | Aeron | Multicast channel or IPC path |
| `feed.wire_version` | yes | Must equal the service's compiled market-data wire version |
| `feed.snapshot_every_ms` | no | Expected reset cadence; readiness uses it to bound the first snapshot |
| `engine.*` | no | Admin/readiness links, never used for writes |
| `contract` | option | Display/chain metadata; the options ledger remains authoritative |
| `heartbeat_ms` | yes | Announcer cadence; service TTL is derived from it |

**Validation rules (fail closed per document):**

- schema supported, `kind` known, document ≤ 64 KiB, valid UTF-8/JSON;
- `symbol` matches `[a-z0-9][a-z0-9_-]{0,63}`, is unique and does not collide with another symbol
  after TDengine table sanitization (`-` → `_`);
- `symbol_id > 0`, unique within the cell, and not already owned by a different `registration_id`;
- `base_asset`/`quote_asset` non-empty and stable for the registration generation;
- `feed.transport` supported by this build (`aeron` requires the feature);
- NATS prefix tokens are non-empty ASCII alphanumerics/`_`/`-`; the seven-subject range does not
  overlap another live symbol's range on the same prefix; wire version matches;
- `registration_id` and `generation` are stable; changing symbol identity or feed coordinates
  requires `retire` + a new registration (a new contract is a new ID);
- option contracts require non-empty `underlying`, `expiry_ts`, `strike`, `right` and `multiplier`;
- one live registration per `symbol`, `symbol_id` and `registration_id`.

A rejected document is quarantined with a reason and a metric; it never creates a partial runtime
or partially updates an existing one.

## 4. Discovery transports

### 4.1 NATS announcements (default)

NATS is already the canonical feed metadata bus and is available on the Profile N path. The lab
server is Core NATS (no JetStream), so the protocol is deliberately soft-state with probes rather
than a retained KV watch.

Detection is event-driven: the service does not scan ports, processes or the Kubernetes API by
default. It detects a new engine when its lifecycle owner announces it, and recovers a missed
announcement by probing. A manually started engine must use the file adapter or the
`market-data-register` CLI, because it has no lifecycle owner to announce it.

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
- A local persisted snapshot (`--discovery-state <file>`) is optional: on startup the service can
  preload the last accepted documents, then reconcile with the probe. It shortens the window where
  a restarted replica does not know a symbol, but heartbeats remain the authority.
- A future JetStream KV bucket (`md-registry`) can replace probe/heartbeat once the NATS HA item
  lands; the document shape and reconcile loop stay the same.
- Production uses NATS accounts: announcers may publish only `announce`; only market-data may
  publish `status`; the data subjects are separate from the discovery subjects.

### 4.2 Kubernetes adapter (operator mode)

The control plane already knows every `SymbolDeployment`, its active symbols, feed group prefix,
stream base and release. A read-only adapter can watch those CRs (and `MarketDataService` for
membership) and synthesize the same registration documents. This is useful when engines publish
over Aeron and no NATS bus exists. It requires read RBAC for the CRDs and is not the V1 default;
the NATS path stays transport-neutral and works on bare metal.

### 4.3 File/static bootstrap (bare metal and tests)

`--discovery-file <path>` reads a JSON array of registration documents and watches the file for
changes (or reloads on `SIGHUP`). This makes the feature testable without NATS and gives the
single-host demo a simple control surface. Static `--symbol` entries are still accepted and are
treated as pre-registered documents with `generation: 1` and an implicit NATS/Aeron source from
the existing flags.

### 4.4 Who announces

The process that owns the engine lifecycle publishes the document; the matching engine itself is
not modified for V1:

- the options **contract-family supervisor** announces each contract before enabling its target;
- the existing `match_supervisor` announces spot/perp children from its `marketData` spec;
- the Kubernetes operator may announce on behalf of CRD-created `SymbolDeployment`s;
- a standalone engine can use a small sidecar/CLI (`market-data-register`) or the file adapter.

The announcer also waits for the service's `ready` acknowledgement before the target is enabled
(§5). This keeps "matching changes stay rare" true: discovery is a supervisor/control-plane
concern, not a new engine state machine.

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
6. The supervisor enables the contract target in the options ledger/BFF only after at least one
   `ready` (production can require a quorum or all replicas). If no acknowledgement arrives within
   `--market-data-ready-timeout`, the contract stays disabled and raises an alert. This fail-closed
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

Retired contracts stay in the read model for the documented retention period (at least the
options expiry/settlement audit window). Live `@depth`/`@trade` subscriptions for a retired symbol
are rejected with a clear `retired symbol` error; historical `@kline`/`/klines` remain available.

### 6.5 Concurrency and shutdown

- One reconcile task owns add/remove/stale transitions; it awaits each runtime's start/stop before
  acknowledging.
- Feed tasks use per-symbol cancellation tokens and the existing drop guards; a stuck feed cannot
  block another symbol.
- Service shutdown stops discovery, cancels every dynamic source, flushes/seals history and
  releases Leases through the existing stop channel.

## 7. History and read model

The history writer is the part that needs the most care because the current start path is static.

- `HistoryRuntime::start` keeps the static symbols and adds a control channel:
  `AddSymbol(SymbolSpec)`, `RemoveSymbol { symbol, retire }`, `RefreshWriter`.
- `AddSymbol` is idempotent: it validates the symbol name, ensures `bars_1s`/`bars_1m`/`bars_5m`
  child tables, loads `bar_state`/gaps/revision, seeds the builder and cursors, opens/replays the
  per-symbol spool file and registers `HistorySymbolStatus`.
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

- `GET /info` returns static and discovered symbols with `feed`, `registration`, `state`,
  `discovered`, `history_ready` and option metadata. The `streams` list stays global.
- `GET /ready` keeps failing only for configured symbols; a discovered symbol that is stale or
  waiting for its first snapshot is reported per symbol and does not take down the process.
  A discovery-only deployment is ready when the discovery transport is connected and at least one
  registration is accepted (or the static set is ready).
- `GET /discovery/status` (new) reports the registry snapshot, per-symbol state, last heartbeat
  age and quarantine reasons; `GET /discovery/events` or a WS control stream can be added later.
- Metrics:
  - `marketdata_discovered_symbols{state}`;
  - `marketdata_discovery_events_total{kind}`;
  - `marketdata_discovery_rejected_total{reason}`;
  - `marketdata_symbol_ready{symbol}`, `marketdata_symbol_last_frame_age_seconds{symbol}`;
  - `marketdata_history_dynamic_symbols{state}` and writer-lease ownership.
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

## 10. Rollout and compatibility

1. **Phase D0 — model and probe.** Add the document, validation, NATS publisher (supervisor) and
   service-side probe/status; expose `/discovery/status`. No dynamic feeds yet. Static behavior is
   unchanged when discovery is off.
2. **Phase D1 — dynamic live symbols.** Mutable symbol map, runtime creation, NATS/Aeron source,
   WS catalogue, `/info`/`/ready`/metrics. A discovered symbol serves depth/trades/BBO.
3. **Phase D2 — dynamic history.** `HistoryControl::AddSymbol/RemoveSymbol`, child-table creation,
   per-symbol Lease, history catalogue and retired-symbol reads.
4. **Phase D3 — supervisor gate.** Register → ready → enable target; retire/drain; options
   integration. Add the Kubernetes CR adapter if needed.
5. **Phase D4 — durability/HA.** JetStream KV registry (after multi-node NATS), persisted state,
   multi-replica ready quorum and soak.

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
| Static compatibility | Discovery off: existing `cargo test`, demo scripts and `/info` output unchanged |
| Live add | Start with discovery only; register a new engine; within TTL `/info` lists it and `@depth`/`@trade`/`@bookTicker`/`@kline_1s` work without restart |
| First trade | Register → wait for `ready` → enable target → first fill appears in `@trade` and as a TDengine bar; no gap notice |
| History | Dynamic symbol creates `bars_1s`/`bars_1m`/`bars_5m` rows; `/klines` and `/bars` return them; restart replays the spool |
| Writer election | Two service replicas, one Lease owner, no duplicate rows; owner loss fails over |
| Restart | Service restart rediscovers via probe/heartbeat; no duplicate symbols/rows; depth repairs from the reset snapshot |
| Conflicts | Duplicate name/id, wire mismatch, bad prefix and stale generation are quarantined with reasons; no partial runtime |
| Retire | Live streams stop, history remains queryable, engine drains; re-register works |
| Scale | Add 100–1,000 symbols dynamically; bounded memory/tasks; no restart; metrics show the live set |
| Failure | NATS disconnect, slow consumer, engine restart and data-dir reset follow §9 |

## 12. Open decisions

1. **Default transport** — NATS announcements vs Kubernetes CR watch; the design recommends NATS
   with the CR adapter as an option.
2. **Ready quorum** — one instance vs all replicas before enabling a contract; production HA may
   require the latter via the operator.
3. **History writer placement** — global dynamic writer vs one per-symbol fast service; the Lease
   makes either safe, but the default affects lab topology.
4. **Retired-symbol retention** — how long live runtimes and WS catalogue entries remain after
   expiry; TDengine retention is independent.
5. **Pre-discovery backfill** — whether an engine can replay trades from its replicated event log
   for a late subscriber; not required if the register-before-trading gate is enforced.
6. **Persisted registry** — file snapshot now, JetStream KV or a CRD registry after NATS HA.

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
