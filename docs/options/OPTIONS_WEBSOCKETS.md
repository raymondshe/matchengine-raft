# Options WebSocket streams (#49c)

Status: **#49c complete** (2026-12-11); the lab soaked 5,000 private connections. A 10k capacity run remains an optional follow-up; terminal adoption of the public mark stream is complete. The REST surface is
complete; this document defines the private user-data stream and the public `/market`/`/public`
aliases without adding a new Deployment, StatefulSet, CRD or controller.

**Short answer.** No new pod. New in-process components: a ledger `StreamUserEvents` feed and
`GetUserOverview` read; a BFF `OptionsWsHub`, listen-key store and Binance event projector; a
market-data option-mark/lifecycle projection; a terminal private-stream hook. New infrastructure
surface: a NATS JetStream KV bucket (the NATS broker already exists) and WebSocket routes in the
existing ingress/nginx. Strict one-active-key semantics and the terminal's public-mark adoption
remain later polish.

**#63f update (2026-12-17).** The listen-key store and private stream are unified across
products. `/api/v3/userDataStream`, `/fapi/v1/listenKey`, `/eapi/v1/listenKey` and the native
`/options/v1/private/listen-key` all create/keepalive/delete in the same `ListenKeyStore`
(shared NATS JetStream KV when `--nats-url` is set, process-local fallback otherwise), and every
store revocation runs local hooks that close matching options and desk sockets with
`listenKeyExpired`. `/private/stream`, `/ws/<listenKey>` and `/demo/api/private/stream` resolve
the target/product alias to the options or desk protocol; spot/perp sockets also accept a shared
listen key (legacy `user_id` remains for the demo trust model). Options reconnects accept
`afterSeq`/`cursor` and replay a bounded 512-frame per-user ring strictly after the cursor
(`seq`/`fid` dedupe, `RESYNC` on a gap/out-of-range cursor) before the connect `SNAPSHOT`; desk
reconnects keep the exact-once `after_log_index`/`after_ordinal` event-ring backfill and gain a
connect `SNAPSHOT`. Normalized `executionReport`/`ORDER_TRADE_UPDATE`/`ACCOUNT_UPDATE` frames
carry explicit `clientOrderId`/`intentId`/`eventId` (and desk `logIndex`/`ordinal`) identifiers.

**Implementation (2026-12-11).** `/market/stream` and `/public/stream` accept the existing hub
protocol and the `optionTrade`/`optionBookTicker`/`optionDepth…` aliases (normalized onto the
engine feed names). The options ledger has `StreamUserEvents` (ordered per-user order/fill/risk/
transfer events derived from apply) and `GetUserOverview` (one atomic all-contract read). The BFF
has `OptionsWsHub`, a 60-minute process-local `ListenKeyStore`, `GET /private/stream` (plus the
native `/ws/<listenKey>` alias), `POST/PUT/DELETE /options/v1/private/listen-key`, and the Binance
`SNAPSHOT`/`OVERVIEW_PATCH`/`ORDER_TRADE_UPDATE`/`ACCOUNT_UPDATE` projector. The terminal
opens the socket, applies the full snapshot once and then only the changed sections, and keeps
the REST reads as the reconnect fallback. The BFF also emits aggregate `GREEK_UPDATE` for held
contracts and transition-only `RISK_LEVEL_CHANGE`. Listen keys are now stored in the shared NATS JetStream
KV bucket with a process-local fallback, cross-replica `revoked` notifications and an 8,192
connection admission cap per replica. Market-data serves `optionMarkPrice`/`!index@arr` from the
pricer, `!optionSymbol` from the registration phase, `optionTicker` from a 24 h rolling trade
window and `optionOpenInterest` from a once-per-minute BFF poll. The 49c-5 lab evidence covers a graceful ledger restart with `1012` resync and a post-reconnect
order push, a BFF replica restart with a still-valid NATS-KV key, cross-replica `DELETE`
revocation, and a 5,000-connection burst (5,000 snapshots, zero errors, 9.9 s). A 10k capacity
run remains an optional follow-up.

Related: [`OPTIONS_BINANCE_API.md`](./OPTIONS_BINANCE_API.md) §7–§8 (wire contracts),
[`OPTIONS_SYSTEM_DESIGN.md`](./OPTIONS_SYSTEM_DESIGN.md) §2.8 (BFF placement),
[`MARKET_DATA_WEBSOCKET.md`](../MARKET_DATA_WEBSOCKET.md) (existing public hub) and
[`OPTIONS_TRADING_UI.md`](./OPTIONS_TRADING_UI.md) (terminal hooks).

---

## 1. Goal and scope

| In scope | Out of scope |
|---|---|
| `/private/stream?listenKey=...` user-data WebSocket for orders, fills, positions, collateral/margin, Greeks and risk-level changes | Replacing the spot/perp desk protocol (the same alias resolves product targets to the desk or options worker) |
| `/market/stream` and `/public/stream` Binance options stream names, combined streams and aliases | A new web framework, message broker or database |
| listen-key `POST`/`PUT`/`DELETE` lifecycle and expiry | Storing listen keys in etcd/CRDs |
| One BFF→ledger ordered event feed so private pushes are not per-user polling | Replicated user-event history in snapshots |
| Public option mark/BBO/trade/depth/bookTicker/kline/symbol events | Public `optionOpenInterest` and full 24 h `optionTicker` in the first slice |
| Terminal private-stream adoption with polling fallback | Sticky sessions or a new gateway |
| Existing `/ws` and `/ws/<stream>` behavior unchanged | Breaking changes to the market-data payloads |

The private stream is **push after commit**, not a client poll: the BFF subscribes once to the
ledger's applied-event feed and fans out locally. A reconnect with `afterSeq`/`cursor` replays
the bounded per-user ring strictly after the cursor (frames carry `seq`/`fid` and the socket
drops duplicates); a cursor outside the retained window emits `RESYNC` and falls back to a fresh
`SNAPSHOT`, with the REST reads as the complete resync source.

---

## 2. What already exists

| Capability | Current implementation | Reusable for #49c |
|---|---|---|
| Public WS hub | `market_data_system/src/session.rs` + `protocol.rs`: `/ws`, `/ws/<stream>`, `/stream?streams=`, 1,024-stream cap, combined wrapper, conflation, queue budgets, ping/pong, `1013`/`1009` close codes | Yes — add route aliases and option stream kinds |
| Public option book/trade feed | Engine depth/trade/bookTicker/kline through discovery registration and NATS | Yes |
| Options marks/Greeks | `options-pricer` publishes one `MarkView` per underlying on `<prefix>.mark.<underlying>` (NATS) and `/v1/mark/{underlying}`; fields include mark, IV, bid/ask IV, Greeks, stress IM/MM | Yes — market-data projects per-contract `optionMarkPrice` |
| Private REST state | BFF `/options/v1/state`, `/account`, `/positions`, `/orders`, `/eapi/v1/marginAccount`, `position`, `openOrders`; ledger `GetUserState` (per contract) | Yes — snapshot/resync source |
| Listen key REST | Shared `ListenKeyStore` behind `/api/v3/userDataStream`, `/fapi/v1/listenKey`, `/eapi/v1/listenKey` and `/options/v1/private/listen-key`; NATS JetStream KV when `--nats-url` is set, process-local fallback otherwise | Reused by the options and desk private sockets with local revocation hooks (#63f) |
| Ledger applied clock | `OptionStateMachine` has `subscribe_state()` (watch of the applied `seq`); every voter applies the same ordered log | Yes — the event feed is derived from the same apply loop |
| Ledger reads | `GetUserState` per contract; `positions_view(user)` uses the derived `user_positions` index; `user_orders` is derived | Add one `GetUserOverview` instead of N per-target reads |
| BFF targets | Each options target has `optionsLedgerAddr`, `optionsContract`, `optionsTarget`, `optionsPricerAddr`, `marketDataAddr`, `optionsUnderlying` | Route per-contract fills to the right symbol |
| Terminal | one `/options/v1/overview` snapshot refreshed by `/private/stream`; public book/tape and `optionMarkPrice` ride the shared `/md/ws`, with `/mdopt`/REST only as fallbacks (no mark poll) | Implemented |

The important gap is the **private event source**. The ledger has no user-event stream today; the
BFF cannot observe a fill, a settlement or a margin change without reading state. That is the
central design decision.

---

## 3. Component impact

No new pod is added. Every change is in-process in an existing binary, plus a NATS JetStream KV
bucket on the existing broker and WebSocket routes in the existing ingress/nginx plumbing.

| Component | Impact | New code / change | New pod? |
|---|---|---|---|
| `options_ledger/` | **High** — add an ordered user-event feed and a one-call user overview | `StreamUserEvents` RPC, `GetUserOverview` RPC, affected-user derivation in `OptionState::apply`, broadcast in `OptionStateMachine::apply`, client helpers, tests | No |
| `order_system/` (options BFF) | **High** — private WS endpoint, connection hub, listen-key validation, ledger-event mapping, resync, backpressure | `options_ws.rs`, `options_events.rs`, NATS-KV listen-key store, `actix-ws` + `async-nats` dependencies, route registration, per-user snapshot cache, tests | No |
| `market_data_system/` | **Medium** — public aliases and option payloads | `/market/stream`, `/public/stream` routes; option stream kinds/aliases; `options_mark.rs` (pricer `MarkView` → per-contract mark); option snapshot/lifecycle/ticker projection; tests | No |
| `options-pricer` | **Low** — additive mark fields only | Add underlying symbol/code to the published view if missing; keep the NATS subject and schema additive | No |
| `trading_terminal/` | **Medium** — consume private push, keep fallback | `optionsPrivate.ts`/`useOptionsPrivateStream.ts`; merge into account/orders/portfolio; reconnect/resync; tests | No |
| `k8s_control_plane/` | **Medium** — config and ingress routes | OrderSystem `streams`/NATS config and args; NATS JetStream enablement/store volume; nginx/Ingress WebSocket routes; quickstart manifest | No (NATS config + volume + routes) |
| NATS | **Low** — shared listen-key store | Enable JetStream (`jetstream { store_dir }`); create the `<cell>-options-listenkeys` KV bucket with `max_age` 60 min; emptyDir in the lab, PVC in production | No (existing NATS pod) |
| `trading_terminal/nginx/` | **Low** — same-origin plumbing | Proxy `/private/stream`, `/market/stream`, `/public/stream` with `Upgrade`/`Connection` and long read timeouts | No |
| `docs/` + tests | **Medium** | This document, API/README/TODO updates, WS integration tests | No |

### 3.1 New in-process components

| New unit | Owner | Responsibility |
|---|---|---|
| `StreamUserEvents` RPC | options ledger | Ordered batches of `(seq, user, change)` derived from applied commands; `resync` marker when the caller is behind |
| `GetUserOverview` RPC | options ledger | One per-user read: account, all positions, open/recent orders, transfers and `seq`; avoids one RPC per contract |
| `OptionUserEvent` types | options ledger | `OrderChanged`, `Fill`, `RiskChanged`, `TransferChanged` with only the ids/event data the BFF needs |
| `OptionsWsHub` | options BFF | Connection registry, one ledger stream per replica, per-user fan-out, coalescing and queue budgets |
| `ListenKeyStore` | options BFF | NATS JetStream KV bucket (`<cell>-options-listenkeys`) with a 60 min bucket `max_age`, shared by all replicas; process-local map fallback for a single-replica lab |
| `OptionsPrivateProjector` | options BFF | Ledger event → `SNAPSHOT` on connect and `OVERVIEW_PATCH` diffs per batch, plus Binance `ORDER_TRADE_UPDATE`/`ACCOUNT_UPDATE`/`GREEK_UPDATE`/`RISK_LEVEL_CHANGE` |
| `OptionsPublicMarks` | market-data | Subscribe to the pricer `MarkView`, map entries to discovered symbols by public `symbol`, merge the local BBO and emit `optionMarkPrice`/`!index@arr` |
| `OptionSymbolLifecycle` | market-data | Emit `!optionSymbol` when a discovered contract becomes `TRADING` |

### 3.2 Configuration surface (additive)

No new CRD. The existing renderers gain optional fields/flags:

```yaml
# OrderSystem.spec (optional; defaults keep the current behavior)
streams:
  private:
    enabled: true                 # default true once the binary supports it
    natsUrl: nats://nats.match-quickstart.svc.cluster.local:4222
    maxConnections: 8192
    queueBytes: 1048576
    pingSecs: 180

# MarketDataService.spec (optional; public aliases are always on)
optionsMark:
  natsPrefix: options.qqq         # pricer subject prefix
  pricerUrl: http://quick-options-pricer.match-quickstart.svc.cluster.local:24810
```

The binary equivalents are `--options-ws*`/`NATS_URL` on the BFF and
`--options-mark-*` on market-data, so bare-metal/quickstart deployments can set them without a
CRD update. The private stream is enabled by default only after 49c-2; until then the flags are
inert. The BFF needs `actix-ws = "0.4.1"` and
`async-nats = { version = "0.53.0", default-features = false, features = ["jetstream", "kv"] }`;
the listen key is 16 random bytes from `getrandom` (or the platform RNG).

There is **no new service, CRD, controller, CronJob, database or broker**. The listen-key bucket
uses the NATS deployment that already carries the options market-data feed, but that deployment
must enable **JetStream** and a small KV store; the lab can use an emptyDir (keys are lost on a NATS
restart and clients resync), production needs a PVC. If NATS is not configured, the BFF falls back
to its process-local key map, which is valid only for a single replica. The BFF also needs a
`--nats-url` argument.

---

## 4. Architecture

```mermaid
flowchart LR
  subgraph Ledger["options_ledger (existing Raft group)"]
    SM["OptionStateMachine.apply\n(seq, affected users)"]
    UE["StreamUserEvents\n(one ordered feed)"]
    OV["GetUserOverview\n(one user read)"]
    SM --> UE
    SM --> OV
  end

  subgraph BFF["order BFF (existing Deployment)"]
    HUB["OptionsWsHub\nper-replica fan-out"]
    MAP["OptionsPrivateProjector\nledger -> Binance events"]
    LK["ListenKeyStore\nJetStream KV, 60 min"]
    HUB --> MAP
    MAP --> HUB
  end

  subgraph MD["market-data (existing Deployment)"]
    PUB["/ws + /market/stream + /public/stream"]
    OMI["OptionsPublicMarks\npricer MarkView + local BBO"]
    OMI --> PUB
  end

  subgraph TERM["trading terminal"]
    T1["private WS client"]
    T2["public book/tape"]
  end

  PRICER["options-pricer\nMarkView NATS/HTTP"] --> OMI
  UE --> MAP
  OV --> MAP
  BFF -->|"/private/stream"| T1
  MD -->|"/market/stream\n/public/stream"| T2
  LK --> BFF
```

The private and public paths are deliberately separate:

- **Private** data is user-scoped and must be authorized. It belongs to the BFF because the BFF
  already owns listen keys, API keys, user targets and the ledger client.
- **Public** data is symbol-scoped. It stays in the market-data service, which already owns the
  hub, conflation and the feed.
- The ledger is the only source of private truth; the market-data service never gets a ledger
  client or a user identity.

---

## 5. Private user-data stream

### 5.1 Listen key

The listen-key REST endpoints for all products now share `ListenKeyStore`: the spot
`/api/v3/userDataStream`, perp `/fapi/v1/listenKey`, options `/eapi/v1/listenKey` and native
`/options/v1/private/listen-key` routes create, extend and delete the same keys, and a deletion
runs local hooks that revoke matching sockets on both the options and desk private streams.
A load balancer can create a key on one BFF replica and route the socket to another, so the
WS handshake uses a shared store.

**Implemented: a NATS KV bucket on the existing NATS deployment.**

```text
bucket: quickstart-options-listenkeys   (the lab) or <cell>-options-listenkeys
key:    hex(16 random bytes)             value: {"user": 7, "expires_ms": ...}
user:   user:<id>                        value: <current key>
bucket max_age: 60 minutes (each put resets the entry age)
```

- `POST /eapi/v1/listenKey` reads the `user:<id>` index; if it points to a live key, it returns that
  key (the current REST behavior), otherwise creates a random key and writes both entries. The body
  is `{"listenKey":"..."}`.
- `PUT /eapi/v1/listenKey` re-puts the same key/value (and a new `expiresMs`) and refreshes the
  `user:<id>` index, so both entries share the same 60-minute age; Binance keeps the key string
  stable. JetStream KV 0.53 has no per-key TTL API, so the bucket `max_age` is the TTL and every
  keepalive is a put. Expiry or key deletion clears `user:<id>` only when it still points at that
  key, so a stale socket cannot remove the index for a newer key.
- The NATS deployment must run JetStream (`jetstream { store_dir }`); the quickstart uses an
  emptyDir, production a PVC. Without JetStream the KV bucket cannot be created. A single-replica
  BFF can use the process-local fallback; multi-replica key validation is the only reason #49c
  needs JetStream, and HA of that store depends on #8 (multi-node NATS).
- `DELETE /api/v3/userDataStream` / `/fapi/v1/listenKey` / `/eapi/v1/listenKey` /
  `/options/v1/private/listen-key` deletes the entries, publishes
  `<cell>-options-listenkeys.revoked` with the key, and runs local revocation hooks; every BFF
  replica closes its local options and desk sockets for that key with `listenKeyExpired`. The
  socket path also revalidates periodically (every 60 s) so a missed event cannot keep a deleted
  key alive. Spot/perp demo routes identify the user with `userId`/`listenKey` query, form or
  JSON parameters.
- Any replica validates the handshake with one KV `get`; no sticky sessions, no new pod.
- TTL is 60 minutes; the BFF sends `{"e":"listenKeyExpired"}` and closes on expiry.
- The NATS URL is passed to the BFF (`--nats-url` or `NATS_URL`). The quickstart and production
  NATS deployments already exist for market data, so this adds no broker.
- **Fallback:** with no NATS URL or without JetStream, the BFF keeps the shared process-local map
  with a warning. That is correct only for one BFF replica and must not be used behind a load
  balancer. **Implemented:** the BFF connects to the bucket on startup, treats a create failure as
  a warning and falls back locally; `DELETE` publishes `<bucket>.revoked` so every replica closes
  its local sockets. The live quickstart validated a key created on one replica and a socket
  opened on another.
- **Trust:** the KV is on the same internal broker as market data; NATS auth/TLS remains #1a.
  A compromised broker can read listen keys, so the bucket must be internal-only.
- **Alternative (not recommended):** a stateless HMAC token cannot implement the Binance
  `PUT`-keepalive contract without either reissuing the key (clients ignore the body) or a
  long-lived token. A Postgres/Redis/CRD session store would solve it but adds a component; NATS
  KV already exists and is the smaller surface.

### 5.2 Ledger event feed

The options ledger adds one server-streaming RPC:

```proto
service LedgerApi {
  // ... existing methods ...
  rpc StreamUserEvents(StreamUserEventsRequest) returns (stream UserEventBatch);
  rpc GetUserOverview(UserOverviewRequest) returns (UserOverviewResponse);
}

message StreamUserEventsRequest {
  // Last applied sequence the caller has processed. The server starts live at
  // the current applied sequence; a mismatch returns a resync marker.
  uint64 after_seq = 1;
  // Optional user-range filter for a sharded BFF. 0/0 means all users.
  uint64 min_user = 2;
  uint64 max_user = 3;
}

message UserEventBatch {
  uint64 seq = 1;
  repeated UserEvent events = 2;
  bool resync = 3;          // caller is behind / ring was restarted
}

message UserEvent {
  uint64 user = 1;
  uint32 contract = 2;
  bytes order_id = 3;       // optional; postcard/LE u128 for account-only changes
  enum Kind {
    ORDER_CHANGED = 0;
    FILL = 1;
    RISK_CHANGED = 2;
    TRANSFER_CHANGED = 3;
  }
  Kind kind = 4;
  bytes fill = 5;           // postcard OptionEvent for FILL
}
```

Why a stream instead of polling:

- The BFF must emit `ORDER_TRADE_UPDATE` for states that leave no lasting read difference
  (a rejected/expired/canceled transition, a fill that is immediately followed by another fill,
  an amend superseded by a fill).
- A per-user state poll at 1 s adds a tail between a commit and the terminal update and N reads
  per active user. The stream is one connection per BFF replica, not one per user.
- The ledger already applies every command in one ordered loop; deriving the affected users there
  is deterministic and free of extra replication.

**Derivation.** `OptionState::apply` builds a `changed_users` list while it applies:
`PlaceOptionIntent`/cancel/amend/bind/reject/expire → the order owner; `ApplyOptionEvents` →
buyer and seller order owners plus a `FILL` event with the `OptionEvent`; `AdjustOptionMargin`,
`LiquidateOptionPosition`, credit/debit, bridge and settlement pages → their users. Batch unions
the list. The list is internal (`#[serde(skip)]` / not in the wire response); the command and
snapshot shape do not change. `OptionStateMachine::apply` publishes
`AppliedUserEvents { seq, users }` on a `tokio::sync::broadcast` after the state lock is released.
The stream task sends the batch to subscribers.

**Filtering and leadership.** The request can carry the BFF shard's user range so a sharded
deployment does not receive every user's events; an unfiltered single BFF omits it. The stream
uses the leader-following ledger client so event order matches the applied log; on a leader change
the BFF reconnects with its last `seq` and treats a mismatch as `resync`.

**No event ring.** Subscribers start at the current applied seq. If a subscriber's `after_seq`
does not match, or its broadcast receiver lags, the server sends `resync: true`; the BFF then
refetches `GetUserOverview` for connected users and closes the private sockets with `1012`
(service restart) so clients reconnect and REST-resync. This keeps the ledger free of a new
replicated history structure and snapshot shape. The two new RPCs are additive gRPC methods; the
existing command/response and snapshot encodings do not change.

**Entity payload.** `ORDER_CHANGED` carries only the order id; the BFF reads the order view. `FILL`
carries the postcard `OptionEvent` (price, volume, notional, taker/maker fee, engine sequence) so
the BFF can emit exact `L`, `l`, `z`, `N`, `n` and `t` without reconstructing the fill. `ap`
(cumulative average) is tracked by the BFF while it is connected; a bounded `GetOrderFills` read
is a later slice if reconnect-exact `ap` is required.

**`GetUserOverview`.** One read returns the settlement-asset account, every position with its
contract, the user's open/recent orders, transfers and `seq`. It replaces N per-contract
`GetUserState` calls and is the snapshot/resync source for the hub. The ledger's existing derived
`user_positions`/`user_orders` indexes make it O(positions + orders for one user). Today the same
data can be composed from the `positions:<user>`, `orders:<user>:<limit>` and one `GetUserState`
read; the RPC is recommended because the snapshot is atomic and one round trip, but it is not a
blocking prerequisite for a BFF-only MVP that already has those reads.

### 5.3 BFF hub and event mapping

`OptionsWsHub` is one per BFF process:

- `connections: Mutex<HashMap<UserId, Vec<ConnectionHandle>>>`, each handle with a bounded
  `mpsc` sender.
- One `ledger_events` task per BFF (lazy, on the first private connection) that calls
  `StreamUserEvents { after_seq: last_seq }`, reconnects with backoff, and on `resync` marks all
  connections stale.
- On `AppliedUserEvents`, fetch `GetUserOverview` once per user per coalescing window (default
  50 ms), diff against the connection's cached snapshot and enqueue the mapped events. If an
  `ORDER_CHANGED` order is outside the overview's recent page, fetch it with `GetOrder(id)`; the
  event's order id is always available.
- The hub never trusts a client-supplied user id; the listen key is the identity.
- A BFF restart drops all sockets; clients reconnect and resync. No shared connection state.

Mapping:

| Ledger transition | Binance event | Notes |
|---|---|---|
| `PendingSubmit`/`Bound` | `ORDER_TRADE_UPDATE` `x=NEW`, `X=NEW` | Client order id from `client_key`; `i` from order id |
| Partial fill | `ORDER_TRADE_UPDATE` `x=TRADE`, `X=PARTIALLY_FILLED` | `l/L/z` from the fill event; `ap` maintained by the BFF |
| Full fill | `ORDER_TRADE_UPDATE` `x=TRADE`, `X=FILLED` | Emit before the position update |
| Cancel/expire/reject | `ORDER_TRADE_UPDATE` `x=CANCELED/EXPIRED/REJECTED` | Rejected carries the reason as `r`/`X` |
| Amend accepted/superseded | `ORDER_TRADE_UPDATE` `x=AMENDMENT`, `X=NEW` | A superseded amend is not replayed |
| Fill/settlement/margin/bridge | `OVERVIEW_PATCH` (+ `ACCOUNT_UPDATE` for the touched contracts) | Native diff against the last frame; unchanged orders/positions are not resent |
| Pricer mark tick | `GREEK_UPDATE` | Only contracts the user holds; 1 s |
| Account crosses close-only/liquidation | `RISK_LEVEL_CHANGE` | Sent on transition, not every tick |
| Listen key expiry/delete | `listenKeyExpired` then close | Code 1000 after the event |

The BFF sends a native `SNAPSHOT` event on connect (and after a resync) with the `seq`, account,
positions and open orders, after replaying any retained frames strictly after a supplied
`afterSeq`/`cursor`. Afterwards it sends `OVERVIEW_PATCH` frames carrying only changed sections
(`account`, `risk`, position/order/transfer/settlement upserts and removed ids), so a fill does
not resend the whole order list. Every emitted frame carries the ledger `seq` (and desktop-style
`u` where relevant) and a connection-unique `fid`; replayed and live duplicates are dropped by
`fid` on the socket. A cursor below the ring floor or ahead of the latest sequence emits `RESYNC`
and then a fresh `SNAPSHOT`. Binance clients ignore unknown `e` values; the terminal applies the
patch locally. The REST reads remain the authoritative full resync path.

### 5.4 Connection lifecycle

```text
POST /eapi/v1/listenKey  ->  key        (also /api/v3/userDataStream, /fapi/v1/listenKey,
                                         /options/v1/private/listen-key: one shared store)
ws /private/stream?listenKey=key[&afterSeq=N]
  <- replayed frames strictly after afterSeq (seq/fid; bounded ring)
  <- SNAPSHOT {seq, account, positions, orders}
  <- OVERVIEW_PATCH / ORDER_TRADE_UPDATE / ACCOUNT_UPDATE / GREEK_UPDATE / RISK_LEVEL_CHANGE
  <- RESYNC when afterSeq is outside the retained ring, followed by SNAPSHOT
  -> ping / pong
  <- listenKeyExpired, close
PUT /eapi/v1/listenKey every <= 60 min
DELETE /eapi/v1/listenKey -> local options and desk sockets carrying the key close
```

- One socket per user is the normal case; multiple sockets are allowed and all receive the same
  events. The terminal opens one.
- 1 MiB in/out payload cap; oversized closes `1009`.
- Server ping every 3 minutes; a pong within 10 minutes; client ping gets a pong.
- Queue overflow closes `1013`; the client reconnects and REST-resyncs.
- One `OVERVIEW_PATCH` is produced per applied ledger batch and per connected user; it carries only
  the sections that changed, so a settlement page for one user does not resend every position.
- Account/position events are latest-value; order events are sequenced and must not be silently
  dropped. If the order queue overflows, close the connection instead of dropping.

### 5.5 Backpressure and ordering

- The ledger feed is ordered by `seq`; a batch is enqueued atomically per connection.
- Per-connection queue: 1 MiB and 256 messages (configurable). Per-process budget: e.g. 64 MiB.
- If a connection is slower than the queue, the hub closes it with `1013`; it never blocks the
  ledger stream or other users.
- Account/position events are latest-value (coalesced); order events are sequenced and must not be
  silently dropped. If the order queue overflows, close the connection instead of dropping.
- A BFF replica that lags its ledger broadcast gets `resync`; it closes sockets rather than
  emitting a gap.

---

## 6. Public streams

### 6.1 Route aliases

Add to the existing market-data Actix server; `/ws`, `/ws/<stream>` and `/stream` remain
unchanged:

| Route | Behavior |
|---|---|
| `GET /market/stream?streams=a/b` | Combined stream, same wrapper as `/stream` |
| `GET /public/stream?streams=a/b` | Combined stream, same hub |
| `GET /market/stream` | Bare control socket (subscribe/unsubscribe), same as `/ws` |
| `GET /public/stream` | Bare control socket |

The `fast_only`/terminal profile still disables the bare sockets; the aliases follow the same
profile. `1024` streams/connection, 5 control messages/s, 24 h lifetime, `1009`/`1013` behavior
are inherited.

### 6.2 Option stream mapping

| Binance name | Source | Slice |
|---|---|---|
| `<symbol>@optionTrade` | Engine TRADE (existing feed) | 49c-1 |
| `<symbol>@depth@100ms/500ms` | Engine depth (existing) | 49c-1 |
| `<symbol>@depth5/10/20@...` | Engine depth (existing) | 49c-1 |
| `<symbol>@bookTicker` | Engine BBO (existing) | 49c-1 |
| `<symbol>@kline_<interval>` | Engine bars / TDengine replay (existing) | 49c-1 |
| `<underlying>@optionMarkPrice` | Pricer `MarkView` + local BBO | 49c-3 (implemented) |
| `!optionSymbol` | Discovery registration phase | 49c-3 (implemented) |
| `<symbol>@optionTicker` | 24 h rolling trade state | 49c-4 (implemented) |
| `<underlying>@optionOpenInterest@<exp>` | BFF `/eapi/v1/openInterest` poll | 49c-4 (implemented) |
| `!index@arr` | Pricer underlying price | 49c-3 (implemented) |

Aliases (normalized before routing): `<underlying>@markPrice` → `optionMarkPrice`,
`<symbol>@trade` → `optionTrade`, `<symbol>@ticker` → `optionTicker`,
`<underlying>@openInterest@<exp>` → `optionOpenInterest`, `!symbol` → `!optionSymbol`,
`!index` → `!index@arr`.

Option symbols arrive from discovery as lowercase CR names (`qqq-261225-650-c`); clients may send
`QQQ-261225-650-C`. The parser lowercases the symbol part, as the existing hub does, while the
payload keeps the canonical display symbol.

### 6.3 Option mark projection

The pricer publishes `<prefix>.mark.<underlying>`:

```json
{"schema":1,"underlying":7,"underlyingPrice":"630.12","underlyingTsMs":...,
 "epoch":42,"tsMs":...,"healthy":true,
 "marks":[{"contract":11,"mark":"10.00","iv":"0.25","bidIv":"0.24","askIv":"0.26",
           "delta":"0.50","gamma":"0.01","vega":"0.10","theta":"-0.05","rho":"0.02",
           "stressImPerContract":"...","stressMmPerContract":"..."}]}
```

`market_data_system` adds an `OptionsMarkSource`:

- Subscribe to the NATS subject (primary) or poll `/v1/mark/{underlying}` (fallback), using the
  existing staleness/quorum semantics.
- Map `contract` ids to discovered runtime symbols; ignore unknown ids (a lagging discovery).
- Merge the pricer `mark`/IV/Greeks with the hub's latest BBO for `bo/ao/bq/aq` and the local
  24 h high/low/volume where available. `rf` is an additive `riskFreeRate` field on the pricer
  view (49c-3) or is omitted in the first mark slice.
- Emit one `optionMarkPrice` per changed contract (not per tick when unchanged); also publish the additive `optionMarkPrice@batch` stream (one frame when any contract mark, BBO, health or index changes carrying `marks: [...]`) and cache its latest frame for replay to late subscribers. Unchanged ticks (only `E`/checkpoint `epoch` advancing) are suppressed. The terminal prefers the batch stream when advertised.
- On a stale/unhealthy pricer, publish the last observation with `healthy:false` (the
  `optionMarkPrice` payload adds a native `h` field; Binance clients ignore it) rather than
  freezing a healthy-looking mark.
- A subscribe-time snapshot returns the latest view; a cold cache requests no engine snapshot
  (marks are off-ledger). The batch mark frame and open-interest rows replay their cached latest
  batch on subscribe so a late subscriber does not wait a full tick or the 60 s OI poll.

No new pod: the task lives in the existing market-data service. The config gains an options mark
source (NATS subject and/or HTTP URL); the control plane renders it from
`MarketDataService.spec.optionsMark` (`underlying`, `underlyingId`, `pricerUrl`, `natsSubject`,
`pollMs`). The pricer `MarkView` entries now carry the public `symbol`, so the market-data service
does not need a ledger client or term matching. The source republishes the last view with
`h:false` when quiet, and maps each entry to its discovered runtime symbol before merging
`bo/ao/bq/aq`.

### 6.4 Open interest and ticker

`optionOpenInterest` is implemented with the low-risk cross-service option: market-data polls the
BFF's public `/eapi/v1/openInterest` once per minute (`MarketDataService.spec.optionsMark.oiUrl`)
and publishes one `<underlying>@optionOpenInterest@<exp>` frame per contract, caching the last
complete batch per expiry so a late subscriber receives it immediately. The BFF read is
cached to one pricer mark per underlying so a 146-contract chain does not make 146 upstream mark
requests. `optionTicker` is derived locally from the service's per-symbol 24 h rolling trade
window (open/high/low/last/volume/quote-volume/trade count) plus the live BBO; it is emitted on
every BBO and trade. A dedicated ledger→NATS OI publisher remains an optional future refinement
if the BFF dependency becomes undesirable; no market-data process gets a ledger client.

---

## 7. Terminal impact

The terminal's options page currently polls:

- `useOptionsAccount` (1 s),
- `useOptionsOrders` (1 s),
- `useOptionsPortfolio` (1 s),
- `useOptionsChain` (1 s) and `useOptionMark` (1 s),
- `useOptionsMarket` uses the terminal's shared `/md/ws` for book/tape and falls back to REST.

#49c adds `useOptionsPrivateStream`:

- Opens `/private/stream` via the same origin (`quick-terminal` nginx or the `orders` host),
  validates the key from `/eapi/v1/listenKey`, applies the connect `SNAPSHOT`, then applies
  `OVERVIEW_PATCH` frames locally (a patch is also the source for account/orders/portfolio
  updates; `ORDER_TRADE_UPDATE`/`ACCOUNT_UPDATE`/`GREEK_UPDATE`/`RISK_LEVEL_CHANGE` remain for
  Binance-compatible clients).
- Keeps the 30 s `/options/v1/overview` reconciliation and REST resync as the fallback. On
  reconnect it waits for `SNAPSHOT` or performs one REST resync.
- Uses the native `SNAPSHOT` event for the first paint; no UI change beyond "live" status.
- Public aliases are optional for the terminal: the shared `/md/ws` path serves book/tape and
  `optionMarkPrice`. `/market/stream` is for Binance-compatible clients and for a future same-origin
  public feed.

No new UI component; the existing account/orders/portfolio components receive fresher data.

---

## 8. Security and multi-replica behavior

- The private WS is authenticated only by the listen key; the handshake must validate the KV
  entry (expiry and user) before allocating a connection. The key is a bearer token and must not
  be logged.
- `Origin` handling: default to same-origin for the terminal; allow an optional configured
  origin for external Binance clients. The BFF's existing cross-origin guard covers mutations;
  the WS handshake needs the same policy.
- The ledger `StreamUserEvents`/`GetUserOverview` RPCs are internal. They expose all users on the
  stream, so they must stay on the trusted ledger network (the same boundary as `Submit`).
- A BFF replica serves only its local sockets. The ledger stream is global per replica, so a user
  can reconnect to any replica and resync. No cross-replica fan-out is required.
- Listen keys are per user and 60-minute TTL. Delete removes the KV entry and publishes a
  revocation event; every replica closes its local sockets and new handshakes fail.
- The terminal's private socket uses the same origin as its REST calls; no CORS change for the
  native UI.
- The public aliases inherit the market-data hub's connection/stream/queue limits and rate
  limiting; they add no auth.

---

**Lab evidence (2026-12-11).** On the OrbStack quickstart (146 contracts, one options ledger) the
BFF returned a native `SNAPSHOT` with `seq=135595` immediately after the handshake. Placing a
1-lot QQQ buy produced `ORDER_TRADE_UPDATE x=NEW`; amending it produced `x=AMENDMENT`; cancelling
produced `x=CANCELED`, all on the same socket with no REST poll in between. A combined
`/market/stream?streams=…@optionBookTicker` subscription produced the combined wrapper with the
client's alias name and `/public/stream` accepted `…@optionTrade`; both normalize onto the engine
feed while the wrapper preserves the subscribed spelling. For 49c-3 the pricer served 146 marks
carrying the public `symbol`; a `qqq@optionMarkPrice`/`!index@arr` subscription returned the
contract mark frame (mark/IV/Greeks/BBO/`h`) and the `indexPriceUpdate` array, `/ready` stayed true
with the synthetic `qqq`/`!index` owners excluded from the gate, and the chain returned to
`Ready 146/146`.

**Scale evidence (2026-12-14).** The same cell with a 200-order history sent a 237,262-byte
`SNAPSHOT` once on connect, then a 1,383-byte `OVERVIEW_PATCH` for a 1-lot placement
(`account` + one order + one removed window row) and a 1,346-byte patch for its cancel. The old
2 s full-snapshot task is gone. On the spot desk, two sockets on the same target both received the
same 19-event page from one shared `/events` watcher, and two asset sockets share one
`(target,user)` poll.

**#59d/#59e close-out (2026-12-15).** The connect `SNAPSHOT` now carries at most a **50-order**
recent window; older history is loaded lazily in bounded cursor pages (100 rows per request,
Load more up to 500 rows) from `GET /options/v1/orders` when the history tab opens. A unit test
pins a single-order/account `OVERVIEW_PATCH` under a documented **4,096-byte**
ceiling (the 1,346–1,383-byte measurements remain the baseline). Per-batch ledger dispatch no
longer reads the ledger-wide overview: it merges per-contract `GetUserState`
(`user_state_after`) and batched `GetOrders` (`orders_after`) for the changed order ids into the
cached overview, and falls back to `user_overview_after` only on a gap/reconnect. Private sockets
also share the per-user admission limiter (default 16 per user, explicit `429`/`503`, slow
consumer close `1013`).

## 9. Rollout slices

| Slice | Scope | Gate |
|---|---|---|
| **49c-1 Public aliases** | `/market/stream`, `/public/stream`, combined wrapper, optionTrade/depth/bookTicker/kline aliases; no OI/ticker | Existing `/ws` unchanged; alias tests and combined-stream close codes |
| **49c-2 Private MVP** | Ledger `StreamUserEvents` + `GetUserOverview`; BFF hub; NATS JetStream KV listen keys (process-local fallback); `ORDER_TRADE_UPDATE` + account/position snapshots; terminal private hook with polling fallback | Fill/cancel/amend push within 100 ms in the lab; reconnect/resync; multi-replica key validation; no new pod |
| **49c-3 Public marks/symbols** | `optionMarkPrice`, `!index@arr`, `!optionSymbol`, `optionTicker` and `optionOpenInterest` are implemented; the terminal patches its chain/ticket from `optionMarkPrice` and uses one `/md/ws` | 10k capacity run is optional; stale/unhealthy mark behavior is covered by the mark map/fallback |
| **49c-4 Greeks/risk/OI** | Implemented: aggregate `GREEK_UPDATE`, transition-only `RISK_LEVEL_CHANGE`, 24 h `optionTicker` and BFF-polled `optionOpenInterest` | BFF OI dependency; 24 h window is per-process and resets on restart |
| **49c-5 HA/soak** | Implemented: ledger restart/resync, BFF roll, cross-replica keys/revocation, 8,192 admission cap and a 5,000-connection burst; 10k capacity is optional | No missed order events; `1012` resync; leader failover; no new deployments |

Rollout order is ledger → BFF → market-data → terminal. The ledger RPC is additive; an old BFF
ignores it. The market-data alias routes are additive. The terminal feature-detects the private
socket and falls back to polling. 49c-2 can ship on the process-local key map with one BFF replica;
switch to JetStream KV when the BFF is scaled horizontally (HA of the KV store follows #8).

---

## 10. Acceptance tests

### Private stream

- `POST /eapi/v1/listenKey` then connect; a second connect with the same key is accepted; unknown
  or expired keys are rejected before the socket is allocated.
- Place → `ORDER_TRADE_UPDATE(NEW)`; partial fill → `x=TRADE, X=PARTIALLY_FILLED` with exact
  `l/L/z/N/n`; full fill → `FILLED`; cancel/expire/reject → the corresponding `x`.
- Amend → `AMENDMENT`; a fill that supersedes the amend does not replay the amendment.
- A fill updates both sides' `ACCOUNT_UPDATE` and emits one changed-section `OVERVIEW_PATCH` per side exactly once.
- A settlement page updates each affected user; a partial page does not leak another user's data.
- `GREEK_UPDATE` only for held contracts; `RISK_LEVEL_CHANGE` only on a threshold transition.
- `PUT` extends; `DELETE` sends `listenKeyExpired`; expiry closes; reconnect sends `SNAPSHOT` and
  no old events.
- Ledger leader kill during a connection: the BFF reconnects, sends `resync`, closes `1012`; the
  client reconnects and REST-resyncs; no duplicate/missing order state.
- Slow consumer: queue overflow closes `1013`; the ledger stream and other users are unaffected.

### Public stream

- `/market/stream?streams=...` and `/public/stream?streams=...` return the combined wrapper;
  `/market/stream` bare accepts `SUBSCRIBE`/`UNSUBSCRIBE`/`LIST_SUBSCRIPTIONS`.
- Option aliases and case-insensitive symbols; combined stream limits; `1009`/`1013`.
- `optionMarkPrice` matches the pricer view and the local BBO; stale/unhealthy pricer does not
  look healthy; unknown contract ids are ignored.
- `!optionSymbol` fires on `TRADING`; `!index@arr` matches the pricer underlying view.
- No ledger client is present in the market-data service.

### Non-goals / explicit checks

- `kubectl get pods` unchanged; no new Deployment/StatefulSet/CronJob/CRD.
- Existing `/ws`, `/stream`, `/options/v1` and `/eapi/v1` behavior unchanged.
- No new snapshot/wire command shape; the ledger `seq` ordering is preserved.

---

## 11. Open decisions

1. **Ledger feed vs BFF polling.** Recommended: `StreamUserEvents` + `GetUserOverview`. A polling
   fallback is acceptable for 49c-1 if the ledger change must wait, but it cannot emit every
   rejected/expired transition exactly.
2. **Listen-key store.** Implemented with NATS JetStream KV; a deployment without JetStream keeps
   the documented process-local fallback. A stateless HMAC token cannot implement the Binance
   60-minute PUT contract without changing clients.
3. **Public OI/ticker.** Implemented with a once-per-minute BFF OI poll and a local 24 h ticker.
   A ledger→NATS OI publisher in the ingestor remains an optional future refinement; the
   market-data service does not acquire a ledger client.
4. **Exact `ap`/trade id.** The fill event gives `l/L/z`; cumulative `ap` is tracked while
   connected. A bounded `GetOrderFills` read is the clean fix for reconnect-exact `ap`.
5. **Snapshot shape.** Native `SNAPSHOT` plus Binance `ACCOUNT_UPDATE` is recommended; a
   Binance-only client can ignore the native event.
6. **Multi-replica one-active-key semantics.** The KV store can enforce one key per user
   (`user -> key` index) if Binance's "one active key" contract is required; the current REST
   behavior returns the existing key. Decide whether to enforce it in the KV or keep multiple
   valid keys.
7. **Public route ownership.** `/market`/`/public` stay on market-data; the BFF must not proxy
   public book/tape. The terminal keeps its `/mdopt/ws` path until the public aliases are stable.
8. **Option symbol casing/payload.** Normalize subscriptions to lowercase CR names; keep the
   canonical display symbol in payloads.
