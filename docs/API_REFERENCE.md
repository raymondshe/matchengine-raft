# Product API reference — Spot, Perpetual and Options

This is the product-facing API map for the three markets served by one order-entry BFF:

| Product | BFF REST | Binance-compatible REST | Public WebSocket | Private user data |
|---|---|---|---|---|
| **Spot** | `/api/v1/*` | `/api/v3/*` (demo subset, incl. `POST/PUT/DELETE /api/v3/userDataStream`) | `/ws`, `/ws/<stream>`, `/stream` | Unified `/api/v1/private/stream` or `/private/stream` (listen key via `/api/v3/userDataStream`, or legacy `user_id`): assets, initial user snapshot, match events and normalized `executionReport`; REST stays for writes and scoped reconciliation |
| **Perpetual** | `/api/v1/*`, `/api/v1/perp/*` | no Binance `/fapi/v1` order API; `POST/PUT/DELETE /fapi/v1/listenKey` plus `/fapi/v1/premiumIndex`, `/fapi/v1/indexPriceKlines` and `/fapi/v1/markPriceKlines` (market data) | same public hub, including `<symbol>@markPrice` | Unified `/api/v1/private/stream` or `/private/stream` (same listen-key store): assets, initial user snapshot, match events and normalized `ORDER_TRADE_UPDATE`/`ACCOUNT_UPDATE`; `/api/v1/perp/account` and conditionals provide scoped REST reads |
| **Options** | `/options/v1/*` | `/eapi/v1/*` | public hub plus `optionMarkPrice`/`optionTicker`/`optionOpenInterest`/`!index@arr`/`!optionSymbol`; `/market/stream` and `/public/stream` aliases | `/private/stream` or `/api/v1/private/stream?target=<option>` (same listen-key store) |

Deep dives:

- Spot ledger/fees: [`spot/FEE_DEDUCTION.md`](./spot/FEE_DEDUCTION.md), [`spot/IN_MEMORY_ASSET_MANAGEMENT.md`](./spot/IN_MEMORY_ASSET_MANAGEMENT.md).
- Perpetual product: [`perp/PERPETUAL_MVP.md`](./perp/PERPETUAL_MVP.md), [`perp/MARK_PRICE.md`](./perp/MARK_PRICE.md), [`perp/LIQUIDATION_AND_FUNDING.md`](./perp/LIQUIDATION_AND_FUNDING.md).
- Options wire contract: [`options/OPTIONS_BINANCE_API.md`](./options/OPTIONS_BINANCE_API.md), [`options/OPTIONS_WEBSOCKETS.md`](./options/OPTIONS_WEBSOCKETS.md).
- The BFF itself: [`../order_system/README.md`](../order_system/README.md).
- The market-data hub: [`../market_data_system/README.md`](../market_data_system/README.md), [`MARKET_DATA_WEBSOCKET.md`](./MARKET_DATA_WEBSOCKET.md).

The engine's internal Actix/gRPC API is documented separately in [`API.md`](./API.md). The product APIs below are the browser/partner-facing surface and never require direct access to an engine or ledger port.

Status: current implementation, 2026-12-31. Spot/perp publish balances, match events and normalized `executionReport`/`ORDER_TRADE_UPDATE`/`ACCOUNT_UPDATE` frames over the unified `/api/v1/private/stream` or `/private/stream` product aliases (`/api/v1/private/assets` remains the wallet-only balance socket); spot grid pages can opt into additive `GRID_SNAPSHOT`/`GRID_UPDATE`/`GRID_ALERT` frames on the same desk socket; options uses the same aliases and listen-key store. All three products share one process-local or NATS JetStream KV listen-key store and local revocation hooks: `/api/v3/userDataStream`, `/fapi/v1/listenKey`, `/eapi/v1/listenKey` and the native `/options/v1/private/listen-key` routes create, keepalive and delete keys that validate on any product's private socket, and revocation sends `listenKeyExpired` and closes matching sockets. Options reconnect replays a bounded per-user ring after `afterSeq`/`cursor` with per-frame `seq`/`fid` dedupe and `RESYNC` on a gap; the desk sockets share one adaptive asset poll per `(target,user)`, one match-event watcher per target with exact-once `after_log_index`/`after_ordinal` backfill, and a per-user socket limiter. The grid projection adds one shared ledger-list poll per grid `(target,user)`, a bounded frame ring and cursor/resync handling. The options stream sends a bounded 50-order `SNAPSHOT` once then changed-section `OVERVIEW_PATCH` frames with a 4,096-byte single-order regression ceiling. The BFF `/metrics` exposes the private-hub gauges. A page keeps one public `/md/ws` (or the `/mdopt/ws` options-cell fallback) and one private socket; only the live browser tab holds them. The demo BFF trusts `user_id` for spot/perp, so a production gateway must supply authentication and authorization. Binance compatibility is subset/projection-based, not drop-in; read [§9](#9-compatibility-summary-and-gaps) before pointing a Binance SDK at these endpoints.

Contents: [Topology](#1-topology-and-target-selection) · [Conventions](#2-common-conventions) · [Spot](#3-spot-bff) · [Perpetual](#4-perpetual-bff) · [Options](#5-options-bff) · [Public WS](#6-public-market-data-websocket) · [Private WS](#7-private-user-data-websocket-options-and-assets) · [Limits](#8-limits-and-failure-behavior) · [Compatibility](#9-compatibility-summary-and-gaps)

---

## 1. Topology and target selection

```
browser / partner
   │  HTTP + WebSocket (one origin)
   ▼
order-entry BFF  ──gRPC──►  spot ledger / perp ledger / options ledger
   │                         │
   │                         └─ dispatchers ──►  one match-engine process per symbol
   │
   └──── public market data ──► market-data system ──► WS + history
```

- One stateless BFF process serves **Spot, Perpetual and Options** targets. A target is one
  engine/symbol (one options contract for an options target). `--targets targets.json` lists them;
  every replica can serve every user.
- **Spot/perp** requests select a target with `target=<target-id>` (for example `gbpusd` or
  `btcusdt-perp`). The terminal discovers products from the Binance-compatible `exchangeInfo`
  documents plus `/delivery/v1/contracts`; `/api/v1/backends` is a sanitized public catalog for
  runtimes that still need it. It never exposes engine/ledger addresses, target ids or routing
  metadata, and the legacy combined state view is retired.
- **Options** requests prefer `symbol=<canonical option symbol>` (for example
  `QQQ-261225-600-C`). `target=` remains accepted for target files and operator scripts; responses
  and status URLs use the public symbol, never the lowercase internal target id
  (`qqq-600c`).
- Spot, perpetual and options have separate engines, books and ledgers. A product's target id is
  **not** interchangeable with another product's target id.

### 1.1 Reference ports

| Service | Typical lab address |
|---|---|
| Order BFF (REST + private WS) | `127.0.0.1:24300` |
| Market data (public WS, `/klines`, discovery) | `127.0.0.1:24800` |
| Spot engine | `127.0.0.1:21001` (gRPC peer port `+1000`) |
| Perpetual engine | `127.0.0.1:21002` (gRPC peer port `+1000`) |
| Options engine (one per contract in the lab) | `127.0.0.1:21201…` |
| Options ledger API | `127.0.0.1:7400` (gRPC) |
| Perpetual ledger API | `127.0.0.1:7200` (gRPC) |

The BFF and market data are the only services a browser or external client should call. Engine and
ledger ports are internal trusted-service endpoints.

### 1.2 Live target metadata

`/api/v1/backends`, the product `exchangeInfo` documents and `/delivery/v1/contracts` carry the
operator's `LiveContract` projection on every target (the public `/api/v1/backends` projection
strips internal topology/routing fields). Spot/perp targets use the same fields; options targets
add the family projection used to gate a chain refresh:

| Field | Product | Meaning |
|---|---|---|
| `phase` | all | `trading`, `close_only`, `closed`, `settling`, `expired`, `settled`, `delisted`, `unavailable`, …. For a ledger-enforced spot target the BFF overlays the replicated ledger close-only gate: a closed gate reports `close_only`, and an unreadable gate reports `unavailable` instead of claiming `trading`. |
| `marketHours` | spot with a calendar | Static exchange calendar (`timezone`, `weekdays`, `openTime`, `closeTime`, `holidays`, `earlyCloses`) plus computed session state: `status` (`open`/`closed`), `sessionPhase` (`regular`, `before_open`, `after_close`, `weekend`, `holiday`), `nextOpenTs` and `nextCloseTs`. Present on `/api/v1/backends` and the spot `exchangeInfo` symbol when the operator configures `TradingSymbol.spec.marketHours`. Outside the regular session `phase=closed` and `tradingStatus=CLOSED`. |
| `chain_revision` | options | Monotonic per-family chain revision; the terminal re-seeds the chain only when it changes |
| `group` | options | LiveContract family name (`QQQ-261225`) |

Every field is omitted when empty/zero, so a target file that predates the `LiveContract`
projection serializes without them and the consumer keeps the legacy behaviour. The options target
catalog also carries a root `catalogRevision` (monotonic across reloads) and per-family
`chainRevision`; the BFF, dispatcher and ingestor reject a reverted catalog revision.

Following Binance, discovery and lifecycle metadata have one client-facing source: the three
product `exchangeInfo` documents (`/api/v3/exchangeInfo`, `/fapi/v1/exchangeInfo`,
`/eapi/v1/exchangeInfo`). They carry the target/feed identity, precision, option terms, `phase`,
`tradingStatus`, `marketHours` (where configured) and `chainRevision`; the sanitized `/api/v1/backends` projection exposes the same public
fields for native clients. The terminal loads these documents (plus `/delivery/v1/contracts` for
delivery) on session start and refreshes them on tab visibility, at the next `marketHours` open/close boundary, or after a `target_closed`
rejection — there is no dedicated target-phase endpoint and no periodic metadata poll. Live feed readiness comes from the public `/md/ws` `status` frame, not
from `/md/ready`; `/md/info` and `/md/ready` remain market-data service internals/probes and are
not read by the terminal. Browser/partner clients use the user-scoped `/api/v1/*` routes plus
the Binance-shaped `/api/v3/*`, `/fapi/v1/*` and `/eapi/v1/*` surfaces.

An options target in `close_only`, `settling`, `expired`, `settled` or `delisted` is close-only for
new risk: the BFF returns `400 options_contract_not_trading` for a non-reduce-only placement before
it reserves collateral or writes an intent. Cancels and reduce-only orders remain available. The
`feed_pending` (market data not ready) is also allowed: the engine and ledger are live, and the
ledger's replicated close-only/last-trade gate remains authoritative (a short still needs a fresh
mark). The BFF and terminal share the same risk-phase set
(`""`, `trading`, `listed`, `ready`, `feed_pending`); `announced`/`initializing` (no active
deployment, engine not ready or ledger contract not applied) remain non-tradeable.

For a ledger-enforced spot target, the BFF overlays the ledger's replicated close-only gate
(`GetTargetStatus`, cached for 500 ms) onto every phase surface: `/api/v1/backends`,
`/api/v3/exchangeInfo`, and `/delivery/v1/contracts` (`status: BREAK`,
`isSpotTradingAllowed: false`) report `close_only` while the gate is closed and `unavailable` when
the gate cannot be read. The terminal shows a “Trading unavailable / close-only” banner in the
ticket, disables new spot Buy/Sell entry (and new perp risk except reduce-only closes), and maps
`409 ledger_rejected` `target_closed` to “This market is temporarily closed for new orders.
Existing orders can still be cancelled.” A perp target's phase remains metadata for its
ledger/mark checks; the ticket enforces the same phase gate. The phase smoke test in
`order_system/src/ledger_order_entry_test.rs` asserts that `phase=trading` implies the ledger
accepts a minimum order and that closing the gate surfaces `close_only`/`BREAK` and rejects a new
order with `target_closed`.

For a spot target with `marketHours`, the BFF's calendar gate rejects `POST /api/v1/orders`,
`POST /api/v1/orders/batch`, `POST /api/v1/orders/amend` and `/api/v1/freeze` outside the regular
session with `400 target_closed` before reserving a ledger hold or writing an engine order. Cancels
and cancel batches remain available; the calendar is evaluated in the BFF (the matching engine
never reads a clock). The terminal shows the session strip with current status, next open/close
countdown, holidays and early closes, disables new risk with a closed-session banner, and refreshes
the catalog at the next session boundary. `TradingSymbol.spec.marketHours` drives this state; the
calendar is excluded from the engine config fingerprint so holiday updates roll the BFF config
without calling the engine `ConfigureSymbol` path.

---

## 2. Common conventions

### 2.1 Decimal values

Prices, quantities, notionals, fees, margin and balances are **exact decimals** carried as JSON
strings. The engine uses 18-scale fixed-point integers; the JSON never uses a binary float. Send
`"100"`, `"0.001"`, `"640.25"`; do not send `1e-3` or a JSON number for a price/quantity.

The BFF and the engine reject values with more fractional digits than the replicated symbol config
allows. Tick/lot rules come from `GET /api/v3/exchangeInfo` (spot),
`GET /fapi/v1/exchangeInfo` (perpetual) or `GET /eapi/v1/exchangeInfo` (options). The terminal
uses those three Binance-shaped documents plus `/delivery/v1/contracts` as its tradeable-product
catalog. It does not read internal topology or the retired combined state view.

All discovery surfaces publish the same canonical identity and precision metadata (#63g):
`symbol` is the canonical public API symbol (uppercase for spot/perp, `QQQ-YYMMDD-STRIKE-C|P` for
options), `targetId` is the internal BFF target id, `contractId` is the options-ledger contract id
when applicable, and `marketDataSymbol` is the `/md/ws` feed/topic key. Precision fields are
camelCase (`priceDecimals`, `priceTick`, `quantityDecimals`, `quantityStep`, `quoteDecimals`) and
Binance `filters` carry the same `tickSize`/`stepSize`; the exchangeInfo documents and delivery
contracts also publish the public symbol-config fields (`symbolId`, `baseAssetClass`,
`quoteAssetClass`, `feeAssetPolicy`, base/quote precision) the terminal needs for client-side
estimates; `/api/v1/backends` keeps its snake_case aliases (`price_decimals`, `price_tick`,
`quantity_step`, …), and native
`/options/v1/contract` also keeps `qtyStep`/`stepSize`. Market-data `/md/info` (service-internal; terminal discovery uses exchangeInfo) keys streams by
`symbol`/`marketDataSymbol`, adds `apiSymbol`, `targetId`, `contractId` and flat option terms
(`underlying`, `expiryDate`, `strikePrice`, `side`, `multiplier`), and its `symbol_id` is opaque:
never compare it with `contractId` or a BFF target id.

Every symbol projection also carries `tradingStatus` (`TRADING`, `CLOSE_ONLY`, `SETTLING`,
`EXPIRED` or `HALTED`) and `stepSize` as an alias of `quantityStep` (#63h/#64b). Options add
`expiryDate`, `lastTradeTs`, `settlementTs` and `cutoffTime` (the close-only/new-risk cutoff from
the OptionExpiry window); spot/perp exchangeInfo documents include the expiry timestamps as
`null`. `/api/v1/backends`, `/eapi/v1/exchangeInfo`, `/options/v1/contract` and `/options/v1/chain`
resolve option `tradingStatus` from the replicated contract status plus the LiveContract phase
and cutoff, so a `listed`/`PENDING` contract is `HALTED` on every surface; chain rows also carry
the raw `status` (`trading`, `listed`, `expiry_halt`, ...). A pending/halted, close-only,
settling or expired contract or passed last-trade cutoff rejects both new-risk placements and
`GET /options/v1/margin/quote` with `400` (`kind: options_contract_not_trading`; `/eapi/v1` code
`-2010` with `reason: "contract_not_trading"`) before a quote or intent is created; cancels and
reduce-only paths stay governed by the ledger gate (reduce-only quotes/orders remain available
only while the ledger accepts reduction). `/options/v1/chain` adds `revision` (the LiveContract
family chain revision), `updatedSince` (newest row timestamp), an `ETag` response header and
`If-None-Match` → `304 Not Modified`.

### 2.2 Time

All times are Unix milliseconds (`E`, `T`, `tsMs`, `expiryTs`, `created_ms`, …). Event order in the
engine is log order `(log_index, ordinal)`, not wall-clock order. `/events` cursors use that pair.

### 2.3 IDs and idempotency

Spot and perpetual trade history use the taker intent's intake timestamp for
both participants and return rows newest-first by `(time, tradeId, orderId)`.
The fill event has no wall-clock timestamp. If the taker timestamp is
unavailable, `time` is zero and does not change between reads.

| ID | Scope | Notes |
|---|---|---|
| `orderId` / `sequence` | one engine book | The engine sequence; keep it for cancel/amend and event correlation. |
| `intent_id` | one ledger/cell | The durable intent id returned by a ledger-only placement. |
| `client_order_id` / `newClientOrderId` | one ledger cell | Reuse the same key and order terms for a retry. Spot retries are subject to the retention window below. |
| `transfer_id` | one bridge ledger | Durable collateral-transfer id. |
| `client_transfer_id` | per user/client | Idempotency key for a wallet transfer. |

The BFF returns `202 Accepted` with a `status_url` when the ledger owns the write asynchronously.
Poll that URL until the state is terminal or `open`; do not resubmit with a new client key.

**Spot retry window.** The ledger keeps open orders and a bounded history of terminal
orders. It targets 100,000 terminal orders per cell, with 1,000 orders of pruning slack.
All users in that cell share the window, so there is no fixed retry duration. Once the
[ledger prunes a terminal order](../ledger/README.md), it also removes the client key.
Replaying the same request can then create a new intent and reserve funds again.

After a long disconnect, a missing status does not prove that placement failed. If the
original outcome is unknown and retention is uncertain, stop automatic retries and
reconcile the saved intent ID and client key against order, fill and balance records
before deciding whether to place another order.

### 2.4 HTTP status and errors

Every REST error uses the shared envelope (#63i):

```json
{"code":-1100,"msg":"…","kind":"bad_request","retryable":false,"retryAfterMs":null,"data":null}
```

`code` is the Binance numeric code, `kind` is the BFF classification, `retryable` marks transient
failures, and `retryAfterMs` is set (1000) when the client should wait; `429` and `503` responses
also carry `Retry-After: 1`. Spot/perp (`/api/v3/*`, `/fapi/v1/*`) and options (`/eapi/v1/*`)
routes return this envelope at the top level (eapi keeps its additive `reason` field on `-2010`).
Native `/api/v1/*` and `/options/v1/*` responses keep their legacy wrapper as a compatibility
alias: the shared envelope is at the top level and the same fields plus `kind`, `message`,
`leader_id` and `leader_addr` are also inside `error`:

```json
{"code":-1100,"msg":"…","kind":"bad_request","retryable":false,"retryAfterMs":null,"data":null,
 "error":{"kind":"bad_request","message":"…","leader_id":null,"leader_addr":null,"code":-1100}}
```

Ambiguous timeouts are `504` / code `-1007` / kind `timeout` / `retryable: true`; they never report
`REJECTED`. Private WebSocket handshake failures keep an `error` string alias alongside the shared
envelope.

Known edge gaps pinned by the functional suite (`tests/api/manifests/routes.json`): Actix extractor
failures (malformed JSON, wrong `Content-Type`, payload limit) return `text/plain` `400`/`413`/`415`
(or an HTML `413` from the 8080 front door) without this envelope; unknown routes/methods return empty `404`/`405`; unknown query parameters and
unknown JSON ticket fields are ignored; native `client_order_id` values longer than the documented
128-byte bound are currently accepted. Product-specific API gaps pinned by the suite include:
compat `orderId` lookups not owner-scoped, fill-history realized PnL on pre-existing perp positions;
delivery conditional triggers not firing on crossed marks, history lacking a created-seq cursor,
ignored settlement `user_id` filter, expired terminal amend returning `404`; options MARKET only on
signed `/eapi/v1`, native STP field absent, retired contracts not addressable for quote/settlement,
`/options/v1/overview?symbol=` ledger-wide across the shared QQQ cell, default leverage risk re-mark
at 1x, and quickstart BFF lacking `--options-api-key` for signed private positive tests. Controlled
clock/mark/expiry and single-worker/ledger restart continuity remain explicit fixture gaps
(`delivery-time-driven-expiry-clock-fixture-required`,
`options-expiry-exercise-settlement-fixture-required`, `options-stale-last-trade-cutoff-fixture-required`,
`options-pricer-stale-checkpoint-fixture-required`, `restart-worker-ledger-continuity-fixture-required`,
etc.); `API-X-02` performs a rolling restart of one stateless `quick-orders` replica and asserts
public read/idempotency continuity.

| Status | Meaning |
|---|---|
| `200` | Immediate read or inline write result |
| `202` | Durable intent accepted; poll `status_url` |
| `400` | Validation/edge rejection (bad shape, symbol, price band, precision, stale mark) |
| `401`/`403` | Missing/invalid options API credentials or a refused browser mutation |
| `404` | Unknown target/order/contract |
| `409` | Conflict (for example an operation that needs the leader) |
| `429` | Admission/rate limit; honor `Retry-After` |
| `503` | Service not configured/ready, no leader, or risk gate closed |

Binance-compatible routes (`/api/v3/*`, `/fapi/v1/*`, `/eapi/v1/*`) use the same numeric code
space (see the options API document for the full code table); `-1001` is unavailable, `-1003`
admission/rate limit, `-1007` timeout, `-1100` bad request, `-1121` invalid symbol, `-2010`
rejected/margin, `-2011`/`-2013` unknown order and `-2018` insufficient balance.

### 2.5 BFF auth and browser safety

- `/api/v1/*` is the user-scoped native BFF API. The legacy combined state view is retired.
  Mutations require an `X-Demo-Action: submit` action header and refuse cross-origin browser
  requests. There is no user authentication in the BFF; `user_id` selects the account.
- `/api/v3/*` is a local unsigned adapter: `X-MBX-APIKEY`, `timestamp`, `recvWindow` and
  `signature` are accepted but ignored. The account is selected with `userId` (default `0`).
- `/eapi/v1/*` private routes require `X-MBX-APIKEY` plus HMAC-SHA256
  `timestamp`/`recvWindow`/`signature`; `--options-api-allow-user-id` is the explicit demo fallback.
- The BFF is intended behind a gateway that owns TLS, authentication and rate limiting. Do not
  expose `/api/v1/*` or the internal engine/ledger ports directly to the public internet.
  Engine/ledger addresses and target routing metadata are stripped from public catalog responses.

### 2.6 Pagination and bounds

| Surface | Bound |
|---|---|
| `/api/v1/book` | 200 rows per response |
| `/api/v1/events` | page limit 1–1000 (default 100); `wait_ms=0` pages share a 10 ms serialized poll-coalescing cache |
| `/api/v1/orders/batch` | up to 64 intents (spot/perp/delivery; see route notes) |
| `/api/v1/orders/cancel/batch` | up to 128 cancels (spot/perp/delivery) |
| `/options/v1/orders/batch` | up to 64 option intents, optionally across contracts |
| `/options/v1/orders/cancel/batch` | up to 128 unique option cancels, optionally across contracts |
| `/options/v1/chain` | bounded chain page (limit/offset/expiry/right) |
| `/options/v1/orders` | 1–512 rows per page (`before`/`cursor` pagination; `X-Options-Next-Before`/`X-Options-Has-More`); serialized body cached until the options ledger applied sequence/catalog revision changes |
| `/options/v1/overview` | one ledger-wide snapshot (200 orders, 64 transfers); serialized body cached until the options ledger applied sequence/catalog revision changes |
| `/eapi/v1` depth | `10`, `20`, `50`, `100`, `500` or `1000` levels (other values return `400 -1130`) |
| Public WS | 1,024 streams per connection, one symbol stream set per subscription |

---

## 3. Spot BFF

Base path: `http://<bff>/api/v1`. Mutations require the action header (`X-Demo-Action: submit`, retained for compatibility).

### 3.1 Routes

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/backends` | Sanitized public target/product metadata: `symbol`, `targetId`, `contractId` (options), `marketDataSymbol`, `tradingStatus`, option terms and precision fields. Internal engine/ledger addresses, target ids and order-routing fields are removed |
| `GET` | `/perp/account?target=…&user_id=…` | User-scoped perp/delivery account block: `account`, `positions`, `mark`, `risk`, `account_risk`, `conditionals`, `transfers`, `seq` (no node/book/catalog internals) |
| `GET` | `/assets?target=…&user_id=…` | Ledger-backed balances (`asset`, `free`, `locked`) |
| `GET` | `/book?target=…&depth=…` | Full book view (bids/asks/stops, capped) |
| `GET` | `/events?target=…&after_log_index=…&after_ordinal=…&limit=…` | Replicated match-event cursor page |
| `POST` | `/orders` | Place one spot/perp order |
| `POST` | `/orders/batch` | Place up to 64 same-target spot/perp/delivery orders; one ledger `SubmitBatch` per user shard and, in inline mode, one engine `Batch` plus one ledger bind batch |
| `GET` | `/orders/{intent_id}?target=…` | Durable ledger intent status |
| `POST` | `/orders/cancel` | Cancel by `side` + `price` + engine `sequence` |
| `POST` | `/orders/cancel/batch` | Up to 128 cancels; ledger mode groups spot/perp/delivery cancel intents into one `SubmitBatch` per user shard |
| `POST` | `/orders/amend` | Amend a resting order/stop |
| `POST` | `/freeze` | Estimate freeze/settlement for a hypothetical order |
| `POST` | `/symbol?target=…` | Configure the one symbol before trading (operator/lab) |
| `POST` | `/wallet/transfer` | Spot ↔ perp/options collateral transfer |
| `GET` | `/wallet/transfers?user_id=…` | Merged transfer history |
| `GET` | `/grids?target=…&user_id=…` | Spot grid list for one user plus the replicated grid policy (`policy`, `grids`, `seq`) |
| `GET` | `/grids/{strategy_id}?target=…&user_id=…` | Strategy detail with rebuilt ladder levels (`levels`), fills/cancelled state, pending action and fingerprint |
| `GET` | `/grids/{strategy_id}/levels?target=…&user_id=…` | Ladder levels with side, working/dormant state, working-child counts and last order id |
| `GET` | `/grids/{strategy_id}/orders?target=…&user_id=…` | Managed child orders with `level`, `slice`, state, engine sequence and filters (`level`, `side`, `state=working|terminal|all`), cursor-paged by `before_seq` + `before_order_id` |
| `GET` | `/grids/{strategy_id}/fills?target=…&user_id=…` | Projected fill history with level/slice, fee asset, exact fee/notional and replay realized PnL, cursor-paged by `before_trade_id` |
| `GET` | `/grids/{strategy_id}/pnl?target=…&user_id=…` | Realized/unrealized/total/gross PnL, fees, funding, matched cycles, inventory and average entry (optional `mark_price`) |
| `GET` | `/grids/{strategy_id}/transfers?target=…&user_id=…` | Parent↔strategy add/take transfer history separate from trading PnL, cursor-paged by `before_seq` |
| `POST` | `/grids` | Create and immediately activate a spot grid or arm a start-triggered grid (ledger `CreateGrid`) |
| `POST` | `/grids/policy` | Operator/lab: update the replicated grid policy and kill switch on every shard of the target cell |
| `POST` | `/grids/{strategy_id}/{action}` | Grid lifecycle fence: `action` is `pause`, `resume`, `stop` or `close`; body `{target, user_id, client_command_id?}`. `action=reconcile` deterministically repairs stale child-order counters, stale child-slice allocation and resolved child-missing pauses from the retained orders |
| `POST` | `/grids/{strategy_id}/funds/{direction}` | Live parent↔strategy transfer: `direction` is `add` or `take`; body `{target, user_id, asset, amount, client_transfer_id?, expected_revision?}` |
| `PATCH` | `/grids/{strategy_id}` | Revisioned TP/SL/range-action edit for an armed or active grid; body `{target, user_id, expected_revision, take_profit_price?, stop_loss_price?, range_action?}` with omitted = unchanged and explicit `null` = clear; returns the updated grid |
| `GET` | `/health`, `/ready` (BFF root, not `/api/v1`) | BFF liveness/readiness |

The spot and perpetual BFF share the same place/cancel/amend/state shapes. The product comes from
the target (`product: "spot"` or `"perpetual"`).

#### 3.1.1 Spot grid MVP routes

The grid MVP runs on existing spot targets (`gbpusd`, `spyiusd`, `xauusd`, ...). The target's replicated
symbol config supplies base/quote asset ids, price tick, lot step and engine symbol id; the grid's
ledger target is the target's configured ledger target (for example `gbpusd` target `1`,
`spyiusd` target `5`, `xauusd` target `6`). All mutations require `X-Demo-Action: submit` and are idempotent at the
ledger; reads are scoped to the user's ledger shard. Full paths:

- `GET /api/v1/grids` — list the user's grids for the target plus the replicated policy and
  `target` metadata (`symbol`, `base_asset`/`quote_asset`, `price_tick`, `quantity_step`,
  `price_decimals`, `quantity_decimals`, `suggested_*` from the live book).
- `POST /api/v1/grids` — create/activate on a spot target (`lower_price`, `upper_price`,
  `grid_count`, `quantity_per_grid`, `reference_price` or `start_trigger_price` +
  `start_trigger_direction`, optional `take_profit_price`, `stop_loss_price`, `range_action`);
  rules come from the target's symbol config.
- `POST /api/v1/grids/policy` — operator/lab policy and kill switch, including concentration
  caps (`max_grids_per_symbol`, `max_same_fingerprint`, `max_trigger_bucket`,
  `max_tp_sl_bucket`, `price_bucket_ticks`), order budgets
  (`max_grid_children_per_user`, `max_grid_children_per_symbol`), dispatcher
  `reserved_risk_slots`, and the `entries_enabled` entry kill switch.
- `POST /api/v1/grids/{strategy_id}/{action}` — `pause`, `resume`, `stop`, `close`.
  A `close` fence cancels the ladder, then the ledger sells the strategy's sellable base
  inventory once with a single market order in the close-order namespace, sweeps any sub-lot
  dust back to the parent and completes the grid flat.
  `action=reconcile` repairs legacy child-order bookkeeping: it rebuilds `working_children`
  from the actual non-terminal child intents, raises `cancelled_qty` to the retained
  cancelled/rejected quantity floor, advances `next_slice` beyond every retained child so
  legacy snapshots whose children all used slice 1 can place fresh children, and fences an
  active grid when its working children are below the recorded count or below `grid_count`
  minus dormant levels. A filled level and its replenishment can share or move between
  levels; the repair checks the total, not whether every level has a child. It also removes
  legacy dormant marks created when a fence cancelled an unsubmitted child (identified by a
  retained cancel outbox) or a wrong-symbol child rejection, fences to pause with
  `child_missing`, completes an already-stopping drain when possible, retries the single
  close market order for a stuck `close` drain with no live close order, and clears a
  resolved child-missing pause/halt once no live children remain so `resume` can place a
  fresh ladder. Genuine post-only dormancy is preserved. The command is idempotent, never
  places ladder orders, and does not reconstruct historical filled quantity or PnL. The body
  is `{target, user_id}`; `client_command_id` is ignored for this action.
- `POST /api/v1/grids/{strategy_id}/funds/{direction}` — `add` or `take` parent↔strategy funds
  (`asset` is the target's base/quote code); pass `client_transfer_id` to retry idempotently.
- `PATCH /api/v1/grids/{strategy_id}` — update mutable risk fields on an `armed` or `active`
  grid. The body requires `target`, `user_id` and `expected_revision`; `take_profit_price`,
  `stop_loss_price` and `range_action` are omitted when unchanged and explicitly `null` to
  clear. At least one field is required. The ledger rechecks ownership, revision, live state,
  tick alignment, TP/SL orientation against the reference or armed trigger and the replicated
  concentration caps before committing the new revision. An unchanged edit returns the current
  revision. The response is the updated grid.
- `GET /api/v1/grids/{strategy_id}` — strategy detail plus rebuilt ladder levels.
- `GET /api/v1/grids/{strategy_id}/levels` — ladder levels with working/dormant state and child counts.
- `GET /api/v1/grids/{strategy_id}/orders` — managed child orders (`level`, `slice`), filterable
  by level/side/state and cursor-paged.
- `GET /api/v1/grids/{strategy_id}/fills` — projected fills with fee asset, notional and replay PnL;
  `available=false` when the PostgreSQL history projection is not configured.
- `GET /api/v1/grids/{strategy_id}/pnl` — realized/unrealized/total PnL, fees, funding, cycles and
  inventory; `mark_price` optionally overrides the live book mid used for unrealized PnL.
- `GET /api/v1/grids/{strategy_id}/transfers` — parent↔strategy transfer history (newest first).

Child orders are ledger outbox intents dispatched to the target's matching engine as post-only
orders. Fill settlement, opposite-child replenishment (partial-fill slices, fee/lot rounding,
durable pending-action fences), managed-child protection and `working_children` reconciliation
commit atomically in the same ledger apply entry. Grid status responses expose
`filled_qty`, `cancelled_qty`, `dormant_levels`, `pending_action`, `last_decision_id` and
`config_fingerprint`. The terminal Grid workspace supports interactive chart-bound drag controls,
per-strategy orders/fills/PnL/transfers detail, a revisioned TP/SL/range editor, drain/close status
and shared bot widgets under `components/bots/`. Its list and detail views consume the dedicated
`GRID_*` projection over the existing private desk socket, with cursor backfill and a scoped REST
fallback.

### 3.2 Place ticket

```json
{
  "target": "gbpusd",
  "user_id": 1,
  "side": "Buy",
  "type": "Limit",
  "tif": "GTC",
  "price": "1.25",
  "volume": "100",
  "volume_unit": "base",
  "post_only": false,
  "stop_price": "0",
  "display_volume": "0",
  "expiry_ms": null,
  "maker_fee_rate": "0.0002",
  "taker_fee_rate": "0.0005",
  "client_order_id": "demo-1",
  "wait_ms": 0
}
```

| Field | Notes |
|---|---|
| `side` | `Buy`/`Sell` (the BFF also accepts the UI spellings) |
| `type` | `Limit` or `Market` only. Engine schema-v11 market-to-limit, trailing-stop, peg and STP-owner shapes are not exposed on this REST ticket; use `tif`/`post_only` for IOC/FOK/post-only behavior. Unsupported variants are rejected (or fail shape deserialization) |
| `tif` | `GTC`, `IOC`, `FOK`, `GTD`, `Day`; `expiry_ms` for GTD |
| `volume_unit` | `base` or `quote` (spot pairs with a quote-volume UI) |
| `price` | Required for limit/stop-limit; market orders use a reference quote price for the hold |
| `stop_price` | Non-zero starts a parked stop; a stop child never rests |
| `display_volume` | Iceberg visible tranche |
| `client_order_id` | Idempotency key; documented bound is 128 bytes. The BFF currently does not reject longer values server-side (known gap pinned by `API-CON-02`); keep client-generated keys under 128 bytes |
| `wait_ms` | Optional per-request wait for the ledger bind (`0..=2000`, capped at 2 s) |

Spot examples:

```sh
# ledger-only spot placement; 202 with a durable intent status URL
curl -s -X POST http://127.0.0.1:24300/api/v1/orders \
  -H 'Content-Type: application/json' -H 'X-Demo-Action: submit' \
  -d '{"target":"gbpusd","user_id":7,"side":"Buy","type":"Limit","tif":"GTC","price":"1.25","volume":"100","client_order_id":"spot-1","wait_ms":0}'

# Save the intent ID and follow the returned status URL. If an old status is
# missing, reconcile the order before replaying spot-1 (see §2.3).
curl -s 'http://127.0.0.1:24300/api/v1/orders/<intent_id>?target=gbpusd'

# cancel the resting order by engine sequence
curl -s -X POST http://127.0.0.1:24300/api/v1/orders/cancel \
  -H 'Content-Type: application/json' -H 'X-Demo-Action: submit' \
  -d '{"target":"gbpusd","user_id":7,"side":"Buy","price":"1.25","sequence":42}'
```

A ledger-only placement returns **HTTP 202** with `intent_id`, `state`, `available`, `held`,
`status_url` and `message`. An inline/migration target may return `200` with the engine result.
A base-volume spot order whose price or quantity is not an exact multiple of the engine symbol's
`price_tick`/`base_lot` is rejected with `400` before the ledger reservation (single placement,
batch and amend); the message names the tick/step.
`/freeze` returns the estimated frozen asset/amount and fill deliveries from the replicated symbol
config and fee policy; it is an estimate, not a ledger balance.

### 3.3 User-scoped reads and balances

`GET /api/v1/state` is retired for terminal clients: the legacy combined snapshot exposed
node/engine/ledger/topology internals and a full book/catalog view to the browser. The terminal
instead receives its initial user snapshot over the private WebSocket (`SNAPSHOT` with assets,
own open orders/stops and the perp/delivery account block), applies live updates from that socket,
and uses focused user-scoped REST reads only for writes, errors and reconciliation:
`GET /api/v3/openOrders` / `GET /fapi/v1/openOrders`, `GET /api/v1/perp/account` and
`GET /api/v1/perp/conditionals`.

`GET /api/v1/assets` returns the selected ledger balances. A spot target aggregates every
spot-ledger asset code known to the target catalog (its pair plus bridge collateral advertised by
perp/options targets, for example USDT and USD), so the Wallet spot card is complete; a perp target
adds the same shared spot ledger balances as the additive `spot_balances` field so its collateral
bridge needs no separate `/api/v1/assets` poll:

```json
{
  "schema_version": 3,
  "target": "gbpusd",
  "user_id": 1,
  "enforced": true,
  "ledger": true,
  "source_target": "gbpusd",
  "balances": [
    {"asset":"GBP","free":"1000","locked":"0"},
    {"asset":"USD","free":"1000","locked":"0"},
    {"asset":"USDT","free":"1000","locked":"0"}
  ]
}
```

### 3.4 Binance-compatible spot `/api/v3`

The BFF also exposes a small adapter for clients that already use Binance conventions. It never calls
Binance and uses no Binance credentials; the demo is unsigned and `userId` selects the account.

For spot `myTrades` and perpetual `userTrades`, pass `X-Next-Cursor` back unchanged
as `cursor` or `before`. New responses return an opaque `time:tradeId:orderId`
cursor matching the time-descending sort, then `tradeId` and `orderId` descending.
Legacy cursors remain accepted: a numeric cursor excludes that entire trade, and a
`tradeId:orderId` cursor resumes after that tied row. The `fromId` filter stays numeric.

| Method | Path | Notes |
|---|---|---|
| `POST` | `/api/v3/order` | `symbol`, `side`, `type`, `quantity`/`quoteOrderQty`, `price`, `stopPrice`, `timeInForce`, `goodTillDate`, `icebergQty`, `newClientOrderId`, `newOrderRespType` (`ACK`/`RESULT`/`FULL`), `waitMs` (0..=2000), `userId` |
| `POST` | `/api/v3/order/cancelReplace` | Atomic cancel-then-place (`STOP_ON_FAILURE`/`ALLOW_FAILURE`) by `cancelOrderId` or `origClientOrderId` |
| `DELETE` | `/api/v3/order` | `symbol` plus `orderId` or `origClientOrderId` |
| `GET` | `/api/v3/order` | `symbol` plus `orderId` or `origClientOrderId` |
| `GET` | `/api/v3/openOrders` | Optional `symbol`; all spot targets otherwise. User-scoped rows carry an additive `desk` object (`order`, `economics`, `leverage`, `parked`) and `X-Desk-State-Version` cursor header |
| `DELETE` | `/api/v3/openOrders` | Required `symbol`; cancels every open order for `userId` on that spot symbol (paginated; per-order `cancelled`/`pending`/`errors` outcomes) |
| `GET` | `/api/v3/account` | Ledger balances; optional `symbol` |
| `GET` | `/api/v3/exchangeInfo` | Replicated symbol filters |
| `GET` | `/api/v3/time` | Server time in ms |
| `GET` | `/api/v3/depth` | Public book snapshot (`symbol`, `limit` 1..=5000, at most 200 engine levels per side): `lastUpdateId`, `bids`, `asks`, `T` |
| `GET` | `/api/v3/trades` | Recent public fills, oldest-first (`symbol`, `limit` 1..=1000): `id`, `price`, `qty`, `quoteQty`, `time`, `isBuyerMaker`, `isBestMatch` |
| `GET` | `/api/v3/historicalTrades` | Fills at/after `fromId` (oldest-first, `limit` 1..=1000) in the same row shape as `/trades` |
| `GET` | `/api/v3/aggTrades` | Aggregate fills per taker order and price (`a,p,q,f,l,T,m,M`; `limit` 1..=1000) |
| `GET` | `/api/v3/klines` | Forwards `symbol`, `interval`, `startTime`/`endTime`, `limit` (1..=1500), `timeZone` to the target's market-data `/klines` with the feed symbol substituted; history requires a configured market-data service |
| `GET` | `/api/v3/ticker/24hr` | Engine-window rolling ticker (`priceChange`, `priceChangePercent` as a percentage, `weightedAvgPrice`, `lastPrice`/`lastQty`, `bidPrice`/`bidQty`, `askPrice`/`askQty`, `openPrice`, `highPrice`, `lowPrice`, `volume`, `quoteVolume`, `openTime`, `closeTime`, `firstId`, `lastId`, `count`); optional `symbol`, otherwise an array over all spot targets |
| `GET` | `/api/v3/ticker/bookTicker` | Top-of-book (`symbol`, `bidPrice`, `bidQty`, `askPrice`, `askQty`, `time`, `lastUpdateId`); optional `symbol` or array |
| `GET` | `/api/v3/allOrders` | PostgreSQL-projected when `PROJECTION_DATABASE_URL` is configured (else retained ledger intents): user order history across all lifecycle states (`symbol`, `userId`, `orderId?` exact, `fromId?` created-seq floor, `startTime?`, `endTime?`, `limit` 1..=1000 default 500, `cursor`/`before` exclusive created-seq); newest-first `ExchangeOrder` rows with durable `clientOrderId`/`intentId`, real placement `time`/`transactTime`; `X-Next-Cursor`/`X-Has-More` headers when paged |
| `GET` | `/api/v3/myTrades` | PostgreSQL-projected when configured (else retained engine event window): user fill history (`symbol`, `userId`, `orderId?` exact, `fromId?` inclusive trade-id floor, `startTime?`, `endTime?`, `limit` 1..=1000 default 500, `cursor`/`before` opaque time cursor, legacy trade-id cursors accepted); newest-first rows by `time` (then `tradeId`/`orderId`) with real `tradeId`/`id`, `orderId`, `intentId`, `clientOrderId`, `price`, `qty`, `quoteQty`, `commission`, `commissionAsset`, `time`, `isBuyer`, `isMaker`, `isBestMatch`; `X-Next-Cursor`/`X-Has-More` headers |

Spot order queries report `cummulativeQuoteQty` as the sum of execution notionals,
including fills before repricing. A value of `-1` means the retained events cannot
account for the full executed quantity or the notional is unavailable. An unfilled
order reports zero.

Supported order types: `LIMIT`, `MARKET`, `STOP_LOSS`, `STOP_LOSS_LIMIT`, `LIMIT_MAKER`;
`TAKE_PROFIT*` is rejected. `orderId` is the engine sequence; `newClientOrderId` is the shared
idempotency key, subject to the [spot retry window](#23-ids-and-idempotency).
`newOrderRespType=ACK|RESULT|FULL` with `waitMs` capped at 2 s returns `202`
and explicit `PENDING_NEW`/`PENDING_CANCEL`/`PENDING_AMEND` only when unresolved after the wait;
lifecycle statuses are `PENDING_NEW`, `NEW`, `PARTIALLY_FILLED`, `FILLED`, `PENDING_CANCEL`,
`PENDING_AMEND`, `CANCELED`, `REJECTED`, `EXPIRED`; a timeout is never `REJECTED`. FULL includes
engine fill rows (`tradeId`, `price`, `qty`, `commission`, `commissionAsset`, `maker`).

---

## 4. Perpetual BFF

A perpetual target uses the same `/api/v1` place/cancel/amend and user-scoped account routes with
`"target":"<perp-target>"` and the perp-only fields:

| Field | Notes |
|---|---|
| `leverage` | Integer leverage; the BFF/ledger validates the instrument cap |
| `reduce_only` | Reduce/close without new initial margin; cannot flip the position |
| `price`/`volume` | Base-volume limit/market orders; market intents carry a reference price for the hold |
| `stop_price` | Rejected for perp intents (use conditionals) |

### 4.1 Perp routes

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/api/v1/perp/positions?target=…&user_id=…` | Isolated-margin positions, size, entry, mark, uPnL, margin, liquidation price |
| `POST` | `/api/v1/perp/conditional` | Place a mark-trigger TP/SL conditional; `202` + `status_url` |
| `GET` | `/api/v1/perp/conditionals?target=…&user_id=…&limit=…` | Conditional list |
| `GET` | `/api/v1/perp/conditionals/{order_id}` | One conditional |
| `POST` | `/api/v1/perp/conditionals/{order_id}/cancel` | Cancel a conditional |
| `GET` | `/api/v1/perp/account?target=…&user_id=…` | The user-scoped perp/delivery account block: account, positions, mark, instrument risk, account risk, conditionals, transfers and ledger `seq` (no node/book/catalog internals) |
| `GET` | `/fapi/v1/openOrders` | Optional perp/delivery `symbol` (`BTCUSDT-PERP`, target id or delivery contract); user-scoped rows carry additive `desk` metadata (`order`, `economics`, `leverage`, `parked`) and `X-Desk-State-Version` |
| `POST` | `/api/v1/wallet/transfer` | Spot ↔ perp collateral bridge |
| `POST/DELETE/GET` | `/fapi/v1/order` | Perp order place/cancel/query with `newOrderRespType=ACK|RESULT|FULL`, `waitMs` (0..=2000), explicit lifecycle statuses and `origClientOrderId` lookup |
| `DELETE` | `/fapi/v1/allOpenOrders` | Required `symbol`; cancels every open perp order for `userId` on that target with per-order `cancelled`/`pending`/`errors` outcomes |
| `GET` | `/fapi/v1/allOrders` | PostgreSQL-projected perp order history when `PROJECTION_DATABASE_URL` is configured (else retained ledger intents) across all lifecycle states (`symbol`, `userId`, `orderId?` exact, `fromId?` created-seq floor, `startTime?`, `endTime?`, `limit` 1..=1000, `cursor`/`before` exclusive created-seq) with durable `clientOrderId`/`intentId` and `X-Next-Cursor`/`X-Has-More` headers |
| `GET` | `/fapi/v1/userTrades` | PostgreSQL-projected when configured (else retained engine window): user fill history (`symbol`, `userId`, `orderId?` exact, `fromId?` inclusive trade-id floor, `startTime?`, `endTime?`, `limit` 1..=1000, `cursor`/`before` opaque time cursor, legacy trade-id cursors accepted); newest-first rows by `time` (then `tradeId`/`orderId`) with real `tradeId`, `orderId`, `intentId`, `clientOrderId`, `side`, `buyer`, `maker`, `price`, `qty`, `quoteQty`, `realizedPnl` (replayed per user fills), `commission`, `commissionAsset`, `time`, `positionSide`, `marginAsset` |
| `GET` | `/fapi/v1/income` | Income history projection (`symbol?`, `userId`, `incomeType?` comma list, `startTime?`, `endTime?`, `limit` 1..=1000, opaque `cursor`/`before` + `X-Next-Cursor`): `REALIZED_PNL` and signed `COMMISSION` rows from fills plus completed `TRANSFER` rows with `income`, `asset`, `time`, `tradeId`/`transactionId`, `orderId`/`intentId`, `info`; reads projected fills/transfers when `PROJECTION_DATABASE_URL` is configured, else retained fills + live perp bridge |
| `GET` | `/fapi/v1/positionRisk` | Required `symbol`, optional `userId`. Read-only projection of the replicated perp position risk: `symbol`, `positionSide`, `positionAmt`, `entryPrice`, `markPrice`, `unRealizedProfit`, `liquidationPrice`, `isolatedMargin`/`isolatedWallet`, `notional`, `marginAsset`, `updateTime`, plus additive `maintenanceMargin`, `equity`, `health` and `adlRank` (`0` when no mark/risk checkpoint exists) |

Conditional ticket:

```json
{
  "target": "btcusdt-perp",
  "user_id": 1,
  "side": "Sell",
  "type": "Limit",
  "price": "59000",
  "volume": "1",
  "trigger_price": "60000",
  "trigger_kind": "stop_loss",
  "reduce_only": true,
  "leverage": 10,
  "client_order_id": "tp-sl-1"
}
```

`type` may be `"Market"` for market-at-trigger; in that case `price` is a positive
reference price used only to size the isolated-margin hold and the stored engine order is a
zero-price market order (`order_type: "market"` in the conditional read). Trigger source is
the replicated mark; last-price stops remain engine stop orders and are not ledger conditionals.

The trigger is the **mark price**, not the last trade. A stale/unhealthy mark or an out-of-band limit
price is rejected before the ledger reservation (`503 perp_mark_stale`/`perp_mark_unhealthy`/
`perp_mark_unavailable`, `400 perp_price_band`). A perp-ledger read rejected over the per-cell read
budget returns `429 perp_read_budget` (the ledger's `RESOURCE_EXHAUSTED` + `retry-after-ms` hint);
retry after the hint or reduce polling. A price or volume that is not an exact multiple of
the instrument `price_tick`/`qty_step` is also rejected with `400` before the hold or durable
intent; the message names the tick/step (for example, `amount must be a multiple of the 0.0001 BTC
step`). The BFF uses `perpMarkAddr` when configured.

### 4.2 Public perpetual market data

The public market-data service serves the perp mark/index projection and WebSocket streams:

- `<symbol>@markPrice` / `<symbol>@markPrice@1s` — mark, index, funding rate, next funding time and
  additive health/source fields;
- `GET /fapi/v1/premiumIndex` — the latest public mark/index/funding view (served by market data,
  and proxied/projected by the BFF from the configured mark service or replicated risk view);
- `GET /fapi/v1/indexPriceKlines`, `GET /fapi/v1/markPriceKlines` — historical index/mark klines;
- the same `trade`/`bookTicker`/`depth`/`kline` streams as spot for the perp engine symbol.

The BFF also exposes the public perpetual REST projections (canonical symbol resolution accepts
`BTCUSDT`, `btcusdt`, `btcusdt-perp` and the target's feed symbol):

| Method | Path | Notes |
|---|---|---|
| `GET` | `/fapi/v1/depth` | Book snapshot with `lastUpdateId`, `bids`, `asks`, `E`, `T` (`limit` 1..=5000, at most 200 engine levels per side) |
| `GET` | `/fapi/v1/trades` | Recent fills oldest-first (`id`, `price`, `qty`, `quoteQty`, `time`, `isBuyerMaker`) |
| `GET` | `/fapi/v1/historicalTrades` | Fills at/after `fromId` (oldest-first, `limit` 1..=1000) |
| `GET` | `/fapi/v1/aggTrades` | Aggregate fills per taker order/price (`a,p,q,f,l,T,m,M`) |
| `GET` | `/fapi/v1/klines` | Market-data `/klines` proxy with the feed symbol substituted |
| `GET` | `/fapi/v1/ticker/24hr`, `/fapi/v1/ticker/bookTicker` | Perp rolling ticker and top-of-book snapshots |
| `GET` | `/fapi/v1/premiumIndex` | `markPrice`, `indexPrice`, `estimatedSettlePrice`, `lastFundingRate`, `nextFundingTime`, `interestRate`, `time`, plus additive `openInterest`, `insuranceBalance`, `fundingEpoch`, `epoch`, `healthy`, `reason`, `sources`; a single object with `symbol`, otherwise an array |
| `GET` | `/fapi/v1/fundingRate` | Latest funding observation (`symbol` required; `startTime`/`endTime`/`limit` filter the single row): `{symbol, fundingTime, fundingRate, markPrice}` |
| `GET` | `/fapi/v1/openInterest` | `{symbol, openInterest, time}` from the latest mark/risk view (`symbol` required) |

The mark/funding/OI endpoints prefer the target's configured perp mark service, then the
market-data `/fapi/v1/premiumIndex` fallback, then the replicated perp risk view. An unavailable
mark service returns `503` with the shared error envelope. Depth/trades/ticker endpoints are the
REST snapshot fallback after a public WS `resync`.

The `/fapi/v1/order`, `/openOrders`, `/allOpenOrders`, history (`/allOrders`, `/userTrades`,
`/income`) and listen-key route subset is implemented, but the broader Binance
account/position/leverage/margin-type/position-mode API is not; perp mutations outside the order
subset still use the BFF `/api/v1/*` routes with a perp target.

`/fapi/v1/exchangeInfo` currently advertises `STOP`, `STOP_MARKET`, `TAKE_PROFIT` and
`TAKE_PROFIT_MARKET` in `orderTypes`, while `/fapi/v1/order` accepts only `LIMIT` and `MARKET`
(known gap pinned by `API-CON-01`/`API-CON-02`). Mark-trigger TP/SL orders are submitted through
the native ledger conditional route `POST /api/v1/perp/conditional`.

### 4.3 Perp private data

The perp collateral balance and the shared spot bridge balances (`spot_balances`) are pushed over
the private desk socket together with the initial `SNAPSHOT` (assets + own open orders + the
perp/delivery account block), and match events arrive on the same socket or the private events
socket (see §7.3). The terminal never polls `/api/v1/assets`, `/api/v1/events` or a combined state
view. Open orders, account, positions, mark, instrument risk and account risk update in place from
normalized `ORDER_TRADE_UPDATE`/`ACCOUNT_UPDATE` frames; explicit writes/errors use the scoped
`/fapi/v1/openOrders` and `/api/v1/perp/account` reads, while `/api/v1/perp/positions` and
`/api/v1/perp/conditionals` remain available for partners.

---

### 4.4 Delivery futures BFF

Inverse COIN-M quarterly delivery targets (`product: "delivery"`) use the same scoped
`/api/v1/perp/account`, `/api/v1/assets`, `/api/v1/orders`, `/api/v1/perp/positions`,
conditional and wallet-transfer routes as perpetuals, with base-coin collateral and inverse
margin/PnL. Contract
lifecycle status (`listed`, `trading`, `close_only`, `expiry_halt`, `settling`, `settled`,
`delisted`) gates new risk; reduce-only orders are allowed in `close_only` and post no initial
margin (only the worst-case base-coin fee reserve is held); delivery ledger engine-order fee rates
are zero and BFF quotes base-coin holds/fees from the replicated contract spec. On
`/delivery/v1/contracts`, the replicated lifecycle is authoritative for `status` and the effective
`phase`: a terminal ledger status (for example `delisted`) is never hidden by stale target
`trading` metadata, while an engine/operator admission phase that already blocks risk is retained.
`tradingStatus` additionally applies the expiry and settlement time gates, so a contract that is
past expiry cannot advertise new risk even if the ledger status has not advanced yet.

| Method | Path | Notes |
|---|---|---|
| `GET` | `/delivery/v1/contracts` | Configured delivery targets with replicated contract metadata (contract ids, expiry/cutoff/settlement timestamps, contract type, display alias, multiplier, fees, margin limits, status and public symbol-config metadata for terminal discovery) |
| `GET` | `/delivery/v1/mark/{symbol}` | Delivery index/mark view (V1 `mark = index`; basis/funding fields zero; `live` flags live mode and `sources` names the provenance) proxied from the cell's `delivery-mark` service; accepts target id, public symbol, display alias or contract id |
| `GET` | `/delivery/v1/positions?user_id=…[&target=…\|&symbol=…]` | User delivery positions with inverse entry, margin, liquidation price and mark |
| `GET` | `/delivery/v1/account?user_id=…[&target=…\|&symbol=…]` | Base-coin delivery collateral account (available/held) |
| `GET` | `/delivery/v1/orders?user_id=…[&target=…\|&symbol=…]` | Delivery intent/order projection from the ledger outbox |
| `GET` | `/delivery/v1/settlements?user_id=…[&contract=…]` | Immutable settlement price/records and insurance-pool shortfall projection |

The native `/delivery/v1` surface is read-only in V1; delivery order entry uses the shared
`/api/v1/orders` contract with `volume_unit: "base"` (integer contracts), `leverage`, optional
`reduce_only`, and delivery-specific `delivery` freeze economics. `deliveryLedgerAddr`,
`deliveryContract`, `deliveryTarget`, `deliveryMarkAddr` and contract terms are configured per
OrderSystem target or derived dynamically from `OrderSystem.spec.deliveryDiscovery` (the operator
renders `delivery-targets.json` and the BFF reloads it without a restart). Administratively closed
delivery contracts disappear from discovery/targets, registrations and REST reads after the ledger
reports `Delisted`; their immutable settlement records and ledger history remain queryable. Risk-increasing orders reject unhealthy/stale marks, live-mode marks without a
non-mock source, and recent marks that jump beyond `maxMarkDeviationBps`; `delivery-mark --live`
publishes an unhealthy error view on fetch failure (retaining the last positive index if any),
never `mockIndex`, and does not checkpoint it.

---

## 5. Options BFF

Options are addressed by the canonical Binance-style symbol:

```
UNDERLYING-YYMMDD-STRIKE-C|P
QQQ-261225-600-C
```

The lowercase engine/CR target id (`qqq-600c`) stays in target files, engine feeds and operator
tooling. Native options routes accept `symbol=` first and `target=` for operator scripts; responses
and `status_url` carry the symbol.

### 5.1 Native `/options/v1`

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/options/v1/contract?symbol=…` | Contract terms, symbol, tick/lot, fees, settlement and leverage |
| `GET` | `/options/v1/contracts?underlying=…` | Retained ledger contract metadata (including retired/settled contracts without a live target) for historical order and exercise labels; optional `symbol=`/`target=` scopes one contract |
| `GET` | `/options/v1/chain?symbol=…&expiry_ts=…&right=…&limit=…&offset=…` | Bounded pricer chain page with marks/IV/Greeks/OI/volume, `revision`, `updatedSince`, per-row `tradingStatus`/terms/precision and an `ETag` (`If-None-Match` → `304`). `symbol` selects the ledger/pricer cell; the page is underlying-wide and does not change when another contract is selected. When the target catalog carries `optionsExpiryTs`/`optionsStrike`/`optionsRight`, the terminal builds the chain locally and calls this only once at page load to seed last/OI/volume; it is not polled. |
| `GET` | `/options/v1/mark?symbol=…` | Mark/IV/Greeks/stress IM/MM and price limits; pricer first, replicated ledger fallback |
| `GET` | `/options/v1/overview?user_id=…[&symbol=…]` | One ledger-wide snapshot: account, positions, orders, transfers, settlements, aggregate risk; `symbol` selects the cell when several are configured |
| `GET` | `/options/v1/state?symbol=…&user_id=…` | One contract's account/position context (compatibility/focused reads) |
| `GET` | `/options/v1/account?user_id=…[&symbol=…\|&underlying=…]` | Collateral account; with `underlying=` returns the underlying-wide account, positions and aggregate margin without selecting a contract target |
| `GET` | `/options/v1/positions?user_id=…[&symbol=…\|&underlying=…]` | Signed positions; `underlying=` returns every matching contract's position without a target |
| `GET` | `/options/v1/margin?symbol=…&user_id=…` | Account risk/margin view |
| `GET` | `/options/v1/margin/quote?symbol=…&user_id=…&side=…&price=…&volume=…&leverage=…&margin_mode=…` | Exact stress-margin/premium quote and risk epoch; non-trading contracts return `400 options_contract_not_trading` before quoting |
| `GET` | `/options/v1/settlement?symbol=…&user_id=…` | Contract settlement record |
| `GET` | `/options/v1/orders?user_id=…&open=…&symbol=…&underlying=…&group=…&side=…&expiry_ts=…&limit=…&before=…` | Scoped order history/open orders; intersects filters, cursor-pages up to 512 rows (headers `X-Options-Next-Before`/`X-Options-Has-More`), rejects `limit` outside 1..=512. An `underlying=` query includes retained contracts on that underlying even after their live target retires. |
| `POST` | `/options/v1/orders` | Durable premium/IM intent; `202` + status URL |
| `POST` | `/options/v1/orders/batch` | Up to 64 durable intents across contracts; groups valid commands per options ledger into one `SubmitBatch`, returns the shared `PlaceBatchOutcome` (`schema_version:3`, `product:"options"`), per-item errors stay item-local and `target` is empty when the batch mixes contracts |
| `GET` | `/options/v1/orders/{id}?symbol=…` | Intent/engine-order projection |
| `DELETE` | `/options/v1/orders/{id}?symbol=…` | Replicated cancel intent; `202` |
| `POST` | `/options/v1/orders/{id}/amend?symbol=…` | Replicated amend + hold delta; `202` |
| `POST` | `/options/v1/orders/cancel/batch` | Explicit server-side batch cancel: `{"user_id":…,"wait_ms":…,"symbol":…,"target":…,"orders":[{"order_id":"…","symbol":"…","target":"…"}]}` (1–128 unique ids; top-level `symbol`/`target` defaults). One `GetOrders` read and one `SubmitBatch` of `CancelOptionIntent` per options ledger, then `wait_ms` (cap 2 s) waits on one `WaitOrders` applied-sequence watch per ledger for terminal or cancel-dead outcomes. Returns `{schema_version,target,product:"options",results:[BatchOrderResult…]}` in request order (`target` empty when mixed contracts); unknown/foreign/mismatched rows are per-item `REJECTED` errors, already-terminal rows are idempotent successes, waits that expire stay `PENDING_CANCEL`, and cancels remain allowed in close-only. Older ledgers fall back to coalesced `GetOrders` polling on `Unimplemented`. |
| `DELETE` | `/options/v1/orders?user_id=…&symbol=&underlying=&group=&side=&expiry_ts=` | Scoped mass cancel across matching contracts (at least one filter); paginates all open orders and returns `{cancelled,pending,errors}` per-order outcomes |
| `POST` | `/options/v1/orders/cancel-all` | Same scoped mass cancel over query filters (`symbol`/`target`/`underlying`/`group`/`side`/`expiry_ts`); `202` with per-order `{cancelled,pending,errors}` |

Native contract/chain/mark/state responses publish canonical identity and precision metadata
(`symbol`, `targetId`, `contractId`, `marketDataSymbol`, `priceTick`, `priceDecimals`,
`quantityStep`/`stepSize`, `quantityDecimals`, `quoteDecimals`, `underlying`, `underlyingCode`,
`expiryDate`, `strikePrice`, `side`, `multiplier`) plus `tradingStatus`, `lastTradeTs`,
`settlementTs` and `cutoffTime` alongside the existing `contractId`/`target`/`expiryTs`/
`strike`/`right`/`qtyStep` aliases; chain rows also include the raw ledger `status`. `/options/v1/state` keeps the public `target` alias while adding `targetId`;
 `/eapi/v1/exchangeInfo` keeps
`priceScale`/`quantityScale` and adds the same camelCase precision metadata.

Place ticket:

```json
{
  "symbol": "QQQ-261225-600-C",
  "user_id": 1,
  "side": "Buy",
  "price": "40.00",
  "volume": "1",
  "reduce_only": false,
  "margin_mode": "standard",
  "leverage": 1,
  "expected_risk_epoch": 12345,
  "max_initial_margin": "5000",
  "client_order_id": "opt-demo-1",
  "wait_ms": 0
}
```

A buy holds `price × multiplier × volume` premium plus fee; a sell holds stress IM plus fee and
requires a fresh risk checkpoint. The short's `expected_risk_epoch` is accepted when it trails the
current checkpoint epoch by at most 5 epochs; an older or future epoch returns
`400 options_stale_risk` (`/eapi/v1` reason `risk_stale`), while paid-in-full buys and reduce-only
orders ignore the expected epoch. The ledger recomputes the quote at apply time with the current
checkpoint. A non-reduce-only placement is rejected with `400 options_contract_not_trading` when
the target's projected `phase` is close-only/settling, the ledger contract is not accepting new
risk (`listed`/pending, `close_only`, `expiry_halt`, `settling`, `settled`, `delisted`), or the
last-trade cutoff has passed; the check runs before premium/IM is reserved or an intent is
created, and `/options/v1/margin/quote` applies the same gate before quoting. Reduce-only
cancels/orders continue only while the ledger accepts reduction. The entry path caches the
contract spec briefly (non-trading states always refresh) and relies on the ledger reserve's
own target close-only and contract gates, so it performs no separate synchronous target-status
read; a fresh `wait_ms=0` placement returns `202` straight from the durable
`PlaceOptionIntent` write without a follow-up bound probe, while a positive `wait_ms` uses the
ledger `WaitOrders` applied-sequence watch (with the legacy polling fallback on
`Unimplemented`). Response `202`:

```json
{
  "schema_version": 1,
  "target": "QQQ-261225-600-C",
  "order_id": "…",
  "intent_id": "…",
  "state": "pending_submit",
  "bound": false,
  "engine_sequence": null,
  "available": "10000",
  "held": "4000",
  "status_url": "/options/v1/orders/…?symbol=QQQ-261225-600-C",
  "message": "durable intent accepted; options-dispatcher will write the engine"
}
```

`POST /options/v1/orders/batch` takes `{"orders":[<place ticket>, …]}` (1–64 tickets; each ticket
may name its own `symbol`/`target`). Duplicate `client_order_id`s on one contract are rejected
before any reservation; a malformed or rejected row reports `error` in place while valid rows
still reserve. Valid commands are grouped by options ledger and submitted in one `SubmitBatch` per
ledger; responses preserve request order and include `intent_id`, `target`, `product:"options"`,
`state`, `status`, `sequence`, `client_order_id`, `price`, `orig_qty`, `executed_qty` and `error`.
When contracts are mixed the top-level `target` is empty; `bind_error` counts intents still
pending for the dispatcher. Batch amend is not provided; use scoped/batch cancel plus batch place
to replace orders.

The terminal applies the private stream's connect `SNAPSHOT`, then only the changed sections in
each `OVERVIEW_PATCH`, as its account/position/order source and uses the public `optionMarkPrice`
stream for marks; `/options/v1/overview` is the first-paint and disconnected fallback, not a
recurring poll. The older per-target state fan-out is not the API contract.

### 5.2 Binance-compatible `/eapi/v1`

The options BFF serves a signed Binance-options subset:

- **public**: `ping`, `time`, `exchangeInfo`, `depth`, `trades`, `historicalTrades`, `klines`,
  `mark`, `ticker`, `index`, `openInterest`, `exerciseHistory` (`depth` accepts
  `10|20|50|100|500|1000`; `index` expects the api underlying form such as `QQQUSD`, not `QQQ`);
- **private**: `marginAccount`/`account`, `position`, `order` (POST/DELETE/GET), `openOrders`,
  `historyOrders`, `userTrades`, `batchOrders` (POST/DELETE; up to 100 orders), `allOpenOrders`
  (symbol-scoped per-order outcomes), `allOpenOrdersByUnderlying` (underlying-scoped per-order
  outcomes), `commission`, `exerciseRecord`, `bill`, `listenKey` (POST/PUT/DELETE).
  Mass-cancel responses are `{cancelled,pending,errors}` arrays of
  `{code,msg,orderId,intentId,clientOrderId,status,engineSequence}` entries; they paginate all
  matching open orders and never touch another symbol/underlying. `GET /eapi/v1/historicalTrades`
  reads the retained engine event window with `fromId`/`limit` filtering (oldest-first) and the
  same fill row shape as `/eapi/v1/trades`; `/eapi/v1/depth` and `/eapi/v1/trades` remain the REST
  fallback after a public stream `resync`. `GET /eapi/v1/historyOrders` supports `orderId` exact,
  `fromId`/`startTime`/`endTime`, `cursor`/`before` and returns `X-Next-Cursor`/`X-Has-More`;
  `GET /eapi/v1/userTrades` returns real replicated fill records with `orderId`/`fromId`/time
  filters. `GET /eapi/v1/bill` reads the ledger-wide transfer table once per user (deduped, not
  copied per contract) and supports `currency`/`asset`, `recordId`, `fromId`,
  `startTime`/`endTime`, `limit` and an opaque `cursor`/`X-Next-Cursor`. `GET
  /eapi/v1/exerciseRecord` projects replicated per-user settlement rows once with the contract's
  real settlement timestamp and `seq`, supporting `symbol`, `startTime`/`endTime`, `fromId`,
  `cursor`/`before`, `limit` 1..=1000 and `X-Next-Cursor`/`X-Has-More`.

Private routes require `X-MBX-APIKEY` plus `timestamp`/`recvWindow`/`signature` HMAC-SHA256.
`--options-api-allow-user-id` is a demo-only fallback. The per-minute `REQUEST_WEIGHT` budget
returns `429` with `Retry-After` and `X-MBX-USED-WEIGHT-1M`. The full field/schema/error contract,
including deviations, is [`OPTIONS_BINANCE_API.md`](./options/OPTIONS_BINANCE_API.md).

---

## 6. Public market-data WebSocket

The market-data service is the single public WebSocket hub for all three products. The BFF serves
the public REST projections above and proxies kline history to this service; the terminal's
`/md/*` and `/mdopt/*` WebSocket routes are same-origin nginx proxies to this service.

### 6.1 Endpoints and profiles

| Route | Profile | Use |
|---|---|---|
| `ws://<market-data>/ws` | terminal | Multi-symbol via `SUBSCRIBE`/`UNSUBSCRIBE` control messages |
| `ws://<market-data>/ws/<stream>` | fast | One fixed symbol stream per connection; no display conflation |
| `ws://<market-data>/stream?streams=a/b` | terminal | Combined wrapper `{"stream":…,"data":…}` |
| `ws://<market-data>/market/stream` | terminal | Options alias, same hub/protocol |
| `ws://<market-data>/public/stream` | terminal | Options public alias, same hub/protocol |

Terminal profile:

```json
{"method":"SUBSCRIBE","params":["eurusd@bookTicker","eurusd@depth@100ms"],"id":1}
{"method":"UNSUBSCRIBE","params":["eurusd@depth@100ms"],"id":2}
{"method":"LIST_SUBSCRIPTIONS","id":3}
```

Every payload carries `s` (lowercase symbol), so several symbols can share one connection. The
subscription set belongs to the connection; switching symbols is an unsubscribe/subscribe on the
same socket. The hub supports ping/pong, a 24-hour lifetime, a 1,024-stream cap, a 1,024-message
FIFO and close code `1013` for slow consumers. Terminal display streams (`bookTicker`, partial
depth and the single-value mark/index/ticker streams) may be conflated; `trade`, `kline`,
`optionMarkPrice` and the engine extensions are sequenced. `optionMarkPrice` is explicitly not
latest-value: it carries one frame per contract per tick.

```sh
websocat ws://127.0.0.1:24800/ws
# {"method":"SUBSCRIBE","params":["btcusdt-perp@markPrice","btcusdt-perp@trade"],"id":1}
# {"method":"SUBSCRIBE","params":["qqq@optionMarkPrice","!index@arr"],"id":2}
```

Control correlation: every `SUBSCRIBE`, `UNSUBSCRIBE` and `LIST_SUBSCRIPTIONS` request echoes the
same `id` (64-bit integer, alphanumeric string up to 36 chars, or `null`) in
`{"result": null, "id": …}` (or `{"result": [...], "id": …}` for `LIST_SUBSCRIPTIONS`); failures
return `{"code": 0|2, "msg": …, "id": …}` with `0` for an unknown symbol/stream and `2` for a
fast-profile symbol mismatch, subscription-limit or global-limit rejection. The fast single-symbol
profile `/ws/<symbol>@<stream>` is exact (no display conflation); `/ws` + `SUBSCRIBE` and
`/stream?streams=…` (wrapped `{"stream": …, "data": …}`) use the terminal profile, which conflates
only latest-value display streams (`bookTicker`, partial depth and ticker/mark) to
`--terminal-conflation-ms` (default 100 ms) while sequenced streams stay exact. `--fast-only`
disables the terminal routes with `404 {"code":"fast_only"}` while keeping `/ws/<symbol>@<stream>`.

Gap recovery and REST fallback: a source gap, reconnect or malformed frame emits
`{"e":"resync","E":…,"s":…,"reason":…}` before a fresh subscribe-time `depthSnapshot`; a late
subscriber that joins with a stale/empty book receives `resync` (`reason:"awaiting_snapshot"`) and
then `depthSnapshot` once the snapshot request on stream 2010 lands. Clients should clear the local
book on `resync`, fetch `GET /api/v3/depth` (spot) or `GET /fapi/v1/depth` (perp) — or
`GET /eapi/v1/depth` for options — and apply the depth rules (`drop u <= lastUpdateId`; first
update requires `U <= lastUpdateId + 1 <= u`; thereafter `U == previous u + 1`). REST trade
snapshots are `GET /api/v3/trades` / `GET /fapi/v1/trades` / `GET /eapi/v1/trades`, with
`historicalTrades` for backfill; klines are on `/api/v3/klines`, `/fapi/v1/klines`,
`/eapi/v1/klines`. The BFF REST routes share the same replicated book/event window as the public
WS projection.

### 6.2 Spot and perpetual streams

| Stream | Payload highlights |
|---|---|
| `<symbol>@trade` | `e`, `E`, `s`, `t`, `p`, `q`, `T`, `m`; no fees/log indices |
| `<symbol>@bookTicker` | `u`, `s`, `b`, `B`, `a`, `A` |
| `<symbol>@depth@100ms`/`@1000ms` | diff depth `U`..`u`, absolute levels |
| `<symbol>@depth5`/`10`/`20`(`@100ms`/`@1000ms`) | partial book `lastUpdateId`, `bids`, `asks` |
| `<symbol>@kline_1s`/`@kline_1m` | `e`, `E`, `s`, `k.{t,T,s,i,o,c,h,l,v,n,x,q}` |
| `<symbol>@markPrice`/`@markPrice@1s` | perp/delivery mark/index/funding and configured spot reference marks such as `spyiusd` (`e: markPriceUpdate`, `p`, `i`, `P`, `r`, `T`, `epoch`, `healthy`, `reason`, `sources`; `r`/`T` are zero for delivery and spot references) |
| `<symbol>@status` | engine watermark/epoch/leader (engine extension) |
| `<symbol>@lifecycle` | visible order lifecycle (engine extension; no fees/errors) |
| `<symbol>@sweep` | one taker with all fills (engine extension) |

Perp example:

```json
{
  "e": "markPriceUpdate",
  "E": 1797136000000,
  "s": "btcusdt-perp",
  "p": "60123.4",
  "i": "60100.1",
  "P": "60100.1",
  "r": "0.0001",
  "T": 1797163200000,
  "epoch": 42,
  "healthy": true
}
```

### 6.3 Options streams

| Stream | Payload highlights |
|---|---|
| `<underlying>@optionMarkPrice` | one frame per contract: `e`, `E`, `s` (contract), `mp`/`mark`, `last`, `volume`, `i` (index), `iv`, `bidIv`/`askIv`, Greeks, `im`/`mm`, `bo`/`ao`/`bq`/`aq`, `epoch`, `h` |
| `<underlying>@optionMarkPrice@batch` | additive batched form: `e:"optionMarkPriceBatch"`, `E`, `i` (index), `u`, `epoch`, `h`, `reason`, `marks:[{s, contract, mp/mark, last, volume, iv, bidIv, askIv, Greeks, im/mm, bo/ao/bq/aq}]`; one frame per pricer tick, cached for replay to late subscribers |
| `!index@arr` | `[{"e":"indexPriceUpdate","E","s","i","p"}]` |
| `!optionSymbol` | contract phase (`ps`: `LISTED`/`TRADING`/`CLOSE_ONLY`/`EXPIRED`/…) |
| `<symbol>@optionTicker` | 24h rolling `b/B/a/A`, `o/h/l/c`, `v/q`, `n`, `w` |
| `<underlying>@optionOpenInterest@<exp>` | `s`, `expiration`, `sumOpenInterest`, `sumOpenInterestUsd`; sequenced per contract (not conflated), so one expiry subscription covers every contract; the latest complete batch is cached and replayed on subscribe |
| `!miniTicker@arr`, `!ticker@arr` | All-market 24 h mini-ticker/ticker arrays over live non-synthetic symbols, sorted by symbol and refreshed every `--all-market-interval-ms` (default 1000 ms; `0` disables); the latest array is hydrated on subscribe |

```json
{
  "e": "optionMarkPrice",
  "E": 1797136000000,
  "s": "qqq-261225-600-c",
  "contract": 1,
  "mp": "41.29",
  "mark": "41.29",
  "i": "640.39",
  "u": "QQQ",
  "iv": "0.25",
  "delta": "93.02",
  "gamma": "0.467",
  "vega": "15.36",
  "theta": "-16.40",
  "im": "12715.84",
  "mm": "12715.84",
  "bo": "41.20",
  "ao": "41.40",
  "h": true
}
```

`optionMarkPrice` is a per-contract fan-out on the underlying stream; do **not** treat it as one
latest value per connection. Clients that advertise `optionMarkPrice@batch` (the terminal prefers
it when advertised) receive one frame per tick carrying every contract mark, avoiding a frame burst
proportional to the chain width. The terminal's mark map normalizes both payloads, filters by
`contract` and patches the selected ticket and every visible chain row.

Public REST companions:

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/klines?symbol=…&interval=…&limit=…` | Binance-shaped klines from TDengine (`--history`) |
| `GET` | `/bars?symbol=…&interval=…&since=…` | Native bars with `seq`/`rev` and gap repair |
| `GET` | `/fapi/v1/premiumIndex?symbol=…` | Latest perp index/mark/funding view |
| `GET` | `/fapi/v1/indexPriceKlines`, `/fapi/v1/markPriceKlines` | Historical perp index/mark klines |
| `GET` | `/info`, `/ready`, `/metrics` | Symbol/stream advertisement and health |

`GET /info` entries are keyed by `symbol` (the lowercase feed/topic key, mirrored as
`marketDataSymbol`); discovery adds `apiSymbol` (the exchangeInfo public symbol), `targetId`,
`contractId` (options), flat contract terms (`underlying`, `expiryDate`, `strikePrice`, `side`,
`multiplier`, `phase`, `chainRevision`) and both camelCase (`priceDecimals`, `priceTick`,
`quantityDecimals`, `quantityStep`, `quoteDecimals`) and legacy snake_case precision fields.
`symbol_id` is an opaque feed-registration id and must not be compared with contract or target ids.

A terminal deployment may expose `/md/*` and `/mdopt/*` as same-origin aliases; these are nginx
paths, not a second protocol. Use the service's `/ws`/`/stream` paths when connecting directly.

---

## 7. Private user-data WebSocket (options and assets)

### 7.1 Listen key

All product listen-key routes share one `ListenKeyStore` (and one set of local revocation hooks):

| Product routes | Notes |
|---|---|
| `POST/PUT/DELETE /api/v3/userDataStream` | Spot; `userId` or `listenKey` query/form/JSON parameter. |
| `POST/PUT/DELETE /fapi/v1/listenKey` | Perpetual; same parameters and shared key. |
| `POST/PUT/DELETE /eapi/v1/listenKey` | Options; signed `/eapi/v1` private auth or the configured allow-user-id fallback. |
| `POST/PUT/DELETE /options/v1/private/listen-key` | Native options route; `{"userId":7}` / `?userId=7` / `?listenKey=…`. |

```sh
# native demo route (trusts userId; protect it at the gateway)
curl -s -X POST http://127.0.0.1:24300/options/v1/private/listen-key \
  -H 'Content-Type: application/json' -d '{"userId":1}'
# {"listenKey":"…"}

# spot/perp demo routes (same store, unsigned userId form)
curl -s -X POST 'http://127.0.0.1:24300/api/v3/userDataStream?userId=1'
curl -s -X POST 'http://127.0.0.1:24300/fapi/v1/listenKey?userId=1'

# Binance-compatible options route (same store; uses the usual signed /eapi/v1 private auth)
# POST /eapi/v1/listenKey?timestamp=<ms>&signature=<hmac>
```

Repeated `POST` for the same user returns the live key; `PUT` resets the 60-minute age; `DELETE`
revokes the key and closes every local desk/options socket carrying it with `listenKeyExpired`.
With `--nats-url`, keys live in the shared NATS JetStream KV bucket and a cross-replica delete
publishes the revocation notification; without it, the process-local fallback is single-replica
only.

### 7.2 Connection and events

```
ws://<bff>/private/stream?listenKey=<key>
ws://<bff>/ws/<listenKey>
ws://<bff>/private/stream?target=<target>&listenKey=<key>   # resolves spot/perp vs options
ws://<bff>/api/v1/private/stream?target=<option>&listenKey=<key>
```

The alias selects the options protocol when `target`/`product` resolves to an options target
(or is literally `options`); `/private/stream` without an explicit product defaults to options
when an options target is configured, while `/api/v1/private/stream` defaults to the desk
protocol. On the options protocol, pass `?afterSeq=<seq>` (alias `cursor`) to replay retained
per-user frames strictly after that ledger sequence before the connect `SNAPSHOT`; frames carry
`seq` and a connection-unique `fid`, duplicates are dropped on the socket, and an out-of-range
cursor emits `RESYNC` and falls back to `SNAPSHOT` (REST remains the full resync source).

```sh
key=$(curl -s -X POST http://127.0.0.1:24300/options/v1/private/listen-key \
  -H 'Content-Type: application/json' -d '{"userId":1}' | jq -r .listenKey)
websocat "ws://127.0.0.1:24300/private/stream?listenKey=$key"
```

The stream is push-after-commit with a bounded per-user reconnect replay ring (512 frames,
strictly `seq > cursor`, values below the retained floor resync). A reconnect gets any replay
frames first, then a fresh `SNAPSHOT`; afterwards only changed sections arrive as `OVERVIEW_PATCH`.
The `SNAPSHOT` carries a bounded **50-order**
recent window (older history is loaded on demand from `GET /options/v1/orders`), and a unit test
pins a single-order/account patch under the documented **4,096-byte** ceiling (lab measurements
1,346–1,383 bytes). Normal ledger dispatch reads one contract's `GetUserState` and the changed
order rows in a batched `GetOrders` call and merges them locally; the full overview is re-read only
on a gap/reconnect. `/options/v1/overview`, `/eapi/v1/marginAccount`, `/eapi/v1/position` and open
orders remain the fallback when the socket is unavailable.

| Event | Meaning |
|---|---|
| `SNAPSHOT` | Full `UserOverviewView` on connect/resync: account, positions, orders, transfers, settlements, risk. |
| `OVERVIEW_PATCH` | Changed sections only (`account`, `risk`, position/order/transfer/settlement upserts and removed ids) against the previous frame; `seq` advances the cursor. This is the terminal's per-event source of truth. |
| `ORDER_TRADE_UPDATE` | Order state/fill update (`o` with `x`/`X`/`l`/`L`/`z`/`n`/`N`) |
| `ACCOUNT_UPDATE` | Balance and changed-position update (`a.B`, `a.P`; `P` carries only contracts touched by the batch) |
| `GREEK_UPDATE` | Aggregate Greeks for held contracts |
| `RISK_LEVEL_CHANGE` | Transition-only close-only/liquidation risk change |
| `listenKeyExpired` | Key revoked/expired (`u` user, `reason`); reconnect with a fresh key and resync REST |

Example order event:

```json
{
  "e": "ORDER_TRADE_UPDATE",
  "E": 1797136000000,
  "T": 1797136000000,
  "o": {
    "s": "QQQ-261225-600-C",
    "c": "opt-demo-1",
    "S": "BUY",
    "o": "LIMIT",
    "q": "1",
    "p": "40",
    "x": "TRADE",
    "X": "FILLED",
    "l": "1",
    "L": "40",
    "z": "1",
    "n": "0",
    "N": "USD",
    "t": 123
  }
}
```

The exact schemas, listen-key semantics and Binance deviations are in
[`options/OPTIONS_WEBSOCKETS.md`](./options/OPTIONS_WEBSOCKETS.md) and
[`options/OPTIONS_BINANCE_API.md`](./options/OPTIONS_BINANCE_API.md) §7–§8.

### 7.3 Spot and perpetual private data

Spot and perp publish the account balance snapshot over a same-origin WebSocket:

```text
ws://<bff>/api/v1/private/assets?target=btcusdt-perp&user_id=1
```

The first frame is sent on connect and the socket then sends only when the balance changes:

```json
{"type":"assets","data":{"schema_version":3,"target":"btcusdt-perp","user_id":1,
 "enforced":true,"ledger":true,"source_target":"btcusdt-perp",
 "balances":[{"asset":"USDT","free":"93853.846758","locked":"6146.153242"}]}}
```

An invalid/unknown target sends `{"type":"error","error":{"kind":…,"message":…}}`. The socket is
same-origin guarded; the demo BFF takes `user_id` from the query, so a production gateway must
supply authentication. A client that cannot open the socket falls back to
`GET /api/v1/assets?target=…&user_id=…` with backoff. All private desk/options sockets share a
per-replica limiter (defaults: 8,192 total, 16 per user); a per-user cap returns `429` with
`Retry-After: 1`, the global cap returns `503`, and a slow consumer whose bounded queue fills is
closed with code `1013`. Idle asset polling backs off from 1 s to 5 s and wakes immediately on a
match event; `/metrics` on the BFF exposes shared-poll/s, changed-frame-ratio, watcher/subscriber
and rejection gauges, plus `order_latency_nanoseconds{hop,quantile}`,
`order_latency_max_nanoseconds{hop}` and `order_latency_count_total{hop}` for the BFF/engine-write/
ledger/outbox hops. `GET /latency/status` returns the full per-hop fixed-bucket snapshot for
interval diffs.

Match events use a separate same-origin socket:

```text
ws://<bff>/api/v1/private/events?target=btcusdt-perp&limit=500
```

A fresh connection starts at the retained **tail** and sends a resync frame instead of replaying
the whole window:

```json
{"type":"resync","data":{"reason":"tail","last_event_id":{"log_index":13875,"ordinal":0},
 "oldest_event_id":{"log_index":11000,"ordinal":3}}}
```

Live pages then arrive only when events exist:

```json
{"type":"events","data":{"events":[{"event_id":{"log_index":13900,"ordinal":0},
 "kind":"rested","order_sequence":51282,…}],"next_after":{…},"has_more":false}}
```

A reconnect with `after_log_index`/`after_ordinal` catches up from that cursor; if it has fallen
out of retention, the server sends `{"type":"resync","data":{"reason":"trimmed",…}}` and resumes
at the tail. Burst pages advance by `next_after` so a page larger than one response is drained
without gaps, and one shared watcher per target serves every socket.

For a `user_id`, the same sockets emit Binance-shaped order/account frames **before** the raw
event page:

```json
{"e":"executionReport","E":1797136000000,"s":"GBPUSD","S":"BUY","o":"LIMIT",
 "q":"0.01","p":"1.25","x":"TRADE","X":"FILLED","i":51282,"l":"0.01","L":"1.24",
 "z":"0.01","n":"0.0001","N":"GBP","prev":null,"remaining":"0"}
```

Spot uses flat `executionReport`; perp uses `{"e":"ORDER_TRADE_UPDATE","o":{…}}` plus a fresh
`{"e":"ACCOUNT_UPDATE","a":{"B":[…],"P":[…]},"mark":…,"instrument_risk":…,"account_risk":…}`
after the ledger ingestor commits (contracts without a position are omitted from `P`). The
terminal patches open orders, account, positions, mark and risk in place from these frames. Its
frequently changing user state rides this WebSocket; REST reads are limited to initial/fallback
snapshots, writes, errors and bounded reconciliation. `GET /api/v1/events` remains for snapshots
and non-browser clients, and accepts `wait_ms` up to 1000.

The terminal uses one multiplexed desk socket for both feeds:

```text
ws://<bff>/api/v1/private/stream?target=btcusdt-perp&user_id=1
ws://<bff>/private/stream?target=btcusdt-perp&listenKey=<key>
```

It carries the same `assets`/`events`/`resync` frame types, a connect
`{"e":"SNAPSHOT","target":…,"user_id":…,"stateVersion":…,"assets":…,"orders":[…],"perp":…}`
frame (own open orders/stops with freeze economics and the user-scoped perp/delivery account
block), and normalized `executionReport`/`ORDER_TRADE_UPDATE`/`ACCOUNT_UPDATE` frames with both
the flat Binance fields and explicit `clientOrderId`/`intentId`/`eventId`
(plus `logIndex`/`ordinal`) identifiers. A listen key validates through the
same shared store as options and revocation sends `listenKeyExpired` before
closing; legacy `user_id` remains accepted for the demo trust model. A
reconnect with `after_log_index`/`after_ordinal` backfills raw events strictly
after the cursor from the bounded event ring without gaps or duplicates (and
emits `resync` when the cursor fell out of retention). `/api/v1/private/assets`
and `/api/v1/private/events` remain available as single-purpose endpoints.
The options protocol is chosen by the same product aliases and is opened only
while the options view is active, so the terminal has one public `/md/ws` (or
the optional `/mdopt/ws` options-cell fallback) plus one private socket at a
time.

The terminal enforces that singleton across browser tabs: one visible/interacted
tab holds a 2 s localStorage lease (`{id, at}` read back after write, 6 s stale
takeover) and keeps `/md/ws` plus its private socket, while background tabs
release both and show no live data (the options page renders an inert
placeholder). Switching products swaps subscriptions on the existing sockets
instead of opening new ones, a superseded socket's close/reconnect events are
ignored, and a socket still CONNECTING is closed only after it opens, so a
rapid tab/product switch cannot accumulate connections. The page also enforces
one private socket globally: opening the desk, wallet-assets or options
listen-key socket closes the previous one, a superseded socket does not
reconnect, and the open state is readable as
`document.documentElement.dataset.privateSockets` (`"1"`/`"0"`).

Orders and positions are not part of the assets frame; the stream's initial `SNAPSHOT` carries
them for the terminal, and explicit user-scoped REST reads are:

- `GET /api/v3/openOrders`, `/fapi/v1/openOrders` — own resting orders/stops with `desk` metadata;
- `GET /api/v1/perp/account` — perp/delivery account, positions, risk, conditionals, transfers;
- `GET /api/v1/perp/positions`, `/api/v1/perp/conditionals` — partner-friendly focused reads;
- `GET /api/v1/wallet/transfers` — collateral history.

The normalized `executionReport`/`ORDER_TRADE_UPDATE` frames are Binance-shaped order/account
pushes on the same product socket; there is no separate Binance user-data stream URL.

#### Spot grid projection (opt-in)

Spot grid pages do not open a second socket. They add `grid=1` to the desk stream and can resume
from the grid cursor:

```text
ws://<bff>/api/v1/private/stream?target=gbpusd&user_id=7&grid=1&grid_limit=500
ws://<bff>/api/v1/private/stream?target=gbpusd&listenKey=<key>&grid=1
```

`grid_limit` (alias `gridLimit`) defaults to **500** and is clamped to **1–1,000**; it bounds the
frames replayed after a cursor. `afterSeq` (alias `cursor`) is the grid-frame cursor on this
projection; the order-event cursor remains `after_log_index`/`after_ordinal`. `grid=1` applies only
to a spot target whose ledger supports grids and is ignored for other targets. The ledger remains
authoritative: detail and write paths still read or submit the scoped strategy state.

Each BFF process keeps one shared watcher per `(target,user)`: it reads the ledger grid list, diffs it
against the last delivered view and emits one `GRID_UPDATE` per changed grid plus changed
`GRID_ALERT` frames. A matching match-event page wakes it immediately; otherwise the poll cadence
backs off 1 → 2 → 4 → 5 s. A key with no subscribers is retained for 30 s and the most recent
**512** frames stay replayable. `gridSeq` and `cursor` are opaque consecutive stream positions;
do not derive them from `ledgerSeq` or the grid's `seq`.

| Frame | Fields |
|---|---|
| `GRID_SNAPSHOT` | `e`, `E` (server ms), `target`, `user_id`, `gridSeq`, `cursor`, `ledgerSeq`, `policy`, `gridTarget`, `grids`, `alerts` |
| `GRID_UPDATE` | `e`, `E`, `target`, `user_id`, `gridSeq`, `cursor`, `ledgerSeq`, plus `strategyId`, `revision`, `seq` (grid `updated_seq`), `kind`, `changes`, `grid`, `alerts`. `grid` is the replacement view or `null` when the strategy left the retained list. |
| `GRID_ALERT` | `e`, `E`, `target`, `user_id`, `gridSeq`, `cursor`, `ledgerSeq`, plus `strategyId`, `revision`, `seq`, `alertId`, `kind`, `severity`, `message`, `data` |

`changes` tags are `risk`, `state`, `children`, `ladder`, `dormant`, `fills`, `pnl`,
`pending_action`, `funds`, `transfers`, `updated`, `created` and `removed`; `kind` is the leading
category. A `GRID_UPDATE` (or `GRID_SNAPSHOT`) carries the complete current alert list for that
grid/connection, so an empty list clears previously projected alerts. Spot MVP alert kinds are
`pending_action`, `close_blocked`, `drain`, `failed`, `risk_exit` and `dormant`, with severities
`critical`, `warning` and `info`. Derivative margin/liquidation, stale-mark and expiry-countdown
alerts are not emitted by the spot MVP.

Once its first shared list sample is available, a fresh connection sends `GRID_SNAPSHOT`. A reconnect carrying a valid cursor receives retained
frames with `gridSeq > cursor`, at most `grid_limit`, then live frames. Too many retained frames, a
cursor below the retained floor, a cursor ahead of the current sequence, an expired/restarted
watcher or a reconnect that lands on a different BFF replica (the ring and cursor floor are
process-local) produces a resync first, followed by a fresh snapshot:

```json
{"type":"resync","data":{"reason":"grid_gap","target":"gbpusd","user_id":7,
 "gridSeq":42,"cursor":42,"oldestGridSeq":30,"lastGridSeq":42}}
```

The reasons are `grid_gap` (cursor ahead, or no retained list yet for that cursor) and
`grid_trimmed` (cursor below the retained floor or the replay page exceeds `grid_limit`). The
terminal drops its cursor on this frame and requires the following `GRID_SNAPSHOT` before treating
the socket as live. Polling `GET /api/v1/grids` is the disconnected fallback and a slow
reconciliation while live. `GET /metrics` adds `order_private_grid_accounts`,
`order_private_grid_subscribers`, `order_private_grid_polls_total` and
`order_private_grid_frames_total`.

---

## 8. Limits and failure behavior

| Limit | Value/behavior |
|---|---|
| BFF JSON body | 1 MiB |
| Client order key | Documented: 128 bytes, `[A-Za-z0-9._:-]`; native placement currently accepts longer keys (known gap) |
| `/api/v1/orders/batch` | 64 intents; spot/perp/delivery ledger products, same target per batch |
| `/api/v1/orders/cancel/batch` | 128 cancels; spot/perp/delivery, ledger-mode batches per shard |
| `/options/v1/orders/batch` | 64 intents; optionally across option contracts, grouped per options ledger |
| `/options/v1/orders/cancel/batch` | 128 explicit cancels; optionally across option contracts, one `SubmitBatch` + terminal `WaitOrders` per options ledger |
| Options chain | bounded page; `limit`/`offset`/`expiry_ts`/`right` |
| Options orders | 1–512 rows |
| Unified REST rate limits | Per-identity counters shared across `/api/v3/*`, `/fapi/v1/*`, `/eapi/v1/*` and public market-data REST: 2,400 request weight/minute; 300 orders/10 seconds and 1,200 orders/minute. Every response carries `X-MBX-USED-WEIGHT-1M`, `X-MBX-ORDER-COUNT-10S` and `X-MBX-ORDER-COUNT-1M` (identity is the mapped API-key user or demo `userId`; unsigned public traffic uses a hashed key/public bucket). The first over-limit request returns `429` with the shared envelope (`-1003` weight, `-1015` order count), `Retry-After: 1` and `retryAfterMs: 1000`; repeated over-limit requests in the same window escalate to `418` with the same envelope/headers. Order counts are charged on order-mutating requests (single order POST/DELETE/cancelReplace, batch/all-open cancel requests). `GET /api/v3/rateLimit/order` and `/fapi/v1/rateLimit/order` return the current 10-second and 1-minute `ORDERS` counts/limits for that identity (`rateLimitType`, `interval`, `intervalNum`, `limit`, `count`). |
| Public WS | 1,024 streams/connection; queue/byte budgets; `1013` on slow consumer |
| Event page | 1–1000; long-poll `wait_ms` ≤1000 |
| Engine write admission | 1,024 in-flight requests and 8,192 in-flight order units per node by default (`/write_batch` costs one request slot plus one order unit per request); `429`/`RESOURCE_EXHAUSTED` over either bound; `--max-inflight-writes 0` disables both |

Failure rules:

- A durable intent (`202`) survives a BFF or dispatcher restart; poll `status_url` and retry with the
  **same** client key.
- A `400` before a ledger reservation consumes no sequence and creates no order.
- A pending/halted, close-only/settling or expired options target rejects a non-reduce-only
  placement and margin quote with `400 options_contract_not_trading` before quoting or reserving
  premium/IM; cancels and reduce-only orders remain while the ledger accepts reduction.
- A stale options mark disables new risk but keeps cancels/reduce-only paths available.
- A perp risk-increasing order on a stale/unhealthy mark or an out-of-band price is rejected before
  the ledger reservation; reduce-only orders skip the mark gate.
- A rejected amend releases its delta; a cancel stays pending until a terminal event.

---

## 9. Compatibility summary and gaps

Legend: ✅ implemented · ◐ partial or different shape · ✗ missing · ➕ extension not present in
Binance.

The tables below compare the current product API with the Binance Spot, USDⓈ-M Futures and Options
surfaces (Binance's 2026 API/WS layout). They are a compatibility map, not a claim of drop-in
parity. The runnable lab acceptance matrix for the review's client-ID, lifecycle, scoping, fast
WebSocket, fill-history, depth-consistency, error/cutoff and listen-key checks is
[`BFF_MARKET_DATA_CONFORMANCE.md`](./BFF_MARKET_DATA_CONFORMANCE.md) (`scripts/bff-market-data-conformance.sh`).

### 9.1 Spot gaps

| Binance surface | Current | Gap / impact |
|---|---|---|
| `GET /api/v3/ping`, `/time`, `/exchangeInfo`, `GET /account`, `POST/DELETE/GET /order`, `GET/DELETE /openOrders` | ✅ | Implemented subset; `DELETE /openOrders` requires `symbol` and is symbol-scoped |
| `POST /api/v3/order/test` | ✗ | No test-order path; use the demo BFF or a tiny live order |
| `POST /api/v3/order/cancelReplace`, `PUT /api/v3/order/amend/keepPriority` | ◐ | `cancelReplace` (`STOP_ON_FAILURE`/`ALLOW_FAILURE`) is implemented; amend exists as `/api/v1/orders/amend`; keep-priority is not exposed |
| OCO / order lists (`/api/v3/orderList/oco`, `/allOrderList`, `/openOrderList`) | ✗ | No OCO or contingent order lists |
| `GET /api/v3/allOrders`, `/myTrades`, `/myAllocations`, `/myPreventedMatches` | ✅/◐ | `/allOrders` and `/myTrades` serve durable order/fill history (PostgreSQL projection when configured, else ledger intents/retained engine window) with real fees/timestamps and `orderId`/`fromId`/time/cursor filters; allocations/prevented-matches remain missing |
| `GET /api/v3/depth`, `/trades`, `/historicalTrades`, `/aggTrades`, `/klines`, `/uiKlines`, `/avgPrice` | ✅/◐ | BFF serves depth/trades/historicalTrades/aggTrades and proxies `/klines` to the market-data history service (engine depth caps at 200 levels per side; trades/aggregates cover the retained engine event window); `uiKlines`/`avgPrice` remain missing |
| `GET /api/v3/ticker/24hr`, `/ticker/price`, `/ticker/bookTicker`, `/ticker/tradingDay`, `/ticker/rollingWindow`, `/rateLimit/order` | ◐ | `/ticker/24hr`, `/ticker/bookTicker` and `/rateLimit/order` (10s/1m ORDERS counts/limits) are served by the BFF; `/ticker/price`, tradingDay and rollingWindow remain missing |
| `POST /api/v3/userDataStream`, `PUT/DELETE /api/v3/userDataStream`; WS `executionReport`, `outboundAccountPosition`, `balanceUpdate`, `listStatus` | ◐ | Listen-key lifecycle is implemented on `POST/PUT/DELETE /api/v3/userDataStream` and shared with perp/options; the unified `/api/v1/private/stream` and `/private/stream` push normalized `executionReport` frames with `clientOrderId`/`intentId`/`eventId` and cursor backfill. Routes are unsigned demo adapters; `outboundAccountPosition`, `balanceUpdate` and `listStatus` are not emitted |
| WS `aggTrade`, `miniTicker`/`!miniTicker@arr`, `ticker`/`!ticker@arr`, `windowTicker`, `!bookTicker`, `avgPrice` | ◐ | Hub has `trade`, `bookTicker`, diff/partial `depth`, `kline`, all-market `!miniTicker@arr`/`!ticker@arr` arrays (configurable cadence) plus engine extensions; no `aggTrade`, `windowTicker`, `!bookTicker` or `avgPrice` streams |
| Kline interval catalogue | ◐ | The engine/hub default is `1s`/`1m`; Binance Spot exposes `1m`–`1M` (and `1s` on newer endpoints) |
| Binance WS API (`order.place`, `order.cancel`, `order.status`, `userDataStream.subscribe`, …) | ✗ | No trading over WebSocket |
| Order types `TAKE_PROFIT`, `TAKE_PROFIT_LIMIT`, OCO/SOR | ✗/◐ | `/api/v3` accepts LIMIT, MARKET, STOP_LOSS, STOP_LOSS_LIMIT and LIMIT_MAKER; TAKE_PROFIT* is rejected |
| HMAC/RSA/Ed25519 API-key auth, `timestamp`, `recvWindow`, `signature` | ✗ | `/api/v3` is an unsigned demo adapter; `userId` selects the account |
| Binance weights, `X-MBX-USED-WEIGHT`, order-count limits, `Retry-After` | ◐ | Unified per-identity weight and 10s/1m order-count limits/headers across spot/perp/options with `429`/`418` + `Retry-After`; `rateLimit/order` visibility is implemented. Endpoint weights are lab-calibrated rather than an exact per-route Binance table |
| Binance error code table | ◐ | A small adapter code subset; native `/api/v1` uses a custom error envelope |

### 9.2 Perpetual gaps

| Binance surface | Current | Gap / impact |
|---|---|---|
| `POST/DELETE/PUT/GET /fapi/v1/order`, `/order/test`, `/batchOrders`, `/countdownCancelAll` | ◐ | `POST/DELETE/GET /fapi/v1/order` implement the perp order subset with ACK/RESULT/FULL and bounded waits; `/order/test`, `/batchOrders` and `/countdownCancelAll` are not exposed on `/fapi/v1`, while native `/api/v1/orders/batch` and `/api/v1/orders/cancel/batch` support perp placement/cancel |
| `DELETE /fapi/v1/allOpenOrders` | ✅ | Symbol-required scoped mass cancel for the perp target with per-order outcomes |
| `GET /fapi/v1/openOrders`, `/allOrders`, `/myTrades`, `/income`, `/commissionRate`, `/forceOrders` | ◐ | `/openOrders`, `/allOrders`, `/userTrades` and `/income` are served from the PostgreSQL perp history projection when configured (else ledger/retained window) with user-scoped desk metadata, pagination, real fees and replayed realized PnL; `/myTrades` alias, `commissionRate` and `forceOrders` remain missing (custom `/api/v1/perp/positions`, `/api/v1/perp/account` and conditionals exist) |
| `GET /fapi/v2/account`, `/balance`, `/fapi/v2/positionRisk` | ◐ | `/fapi/v1/positionRisk` exposes the isolated position, liquidation price, mark/uPnL and additive `adlRank`/`health`; `/api/v3`-style account/balance remain on `/api/v1/perp/positions`/`state` and `/fapi/v2` aliases are not present |
| `POST /fapi/v1/leverage`, `/marginType`, `/positionMargin`, `/positionMode`, `/multiAssetsMargin` | ✗ | Leverage is chosen on the order ticket; no account-level leverage/margin-mode mutation routes |
| `POST/PUT/DELETE /fapi/v1/listenKey`; WS `ACCOUNT_UPDATE`, `ORDER_TRADE_UPDATE`, `MARGIN_CALL`, `ACCOUNT_CONFIG_UPDATE`, `TRADE_LITE` | ◐ | Shared listen-key lifecycle is implemented on `POST/PUT/DELETE /fapi/v1/listenKey`; the unified private sockets push normalized `ORDER_TRADE_UPDATE` and `ACCOUNT_UPDATE` frames with `clientOrderId`/`intentId`/`eventId` and cursor backfill. `MARGIN_CALL`, `ACCOUNT_CONFIG_UPDATE`, `TRADE_LITE` and orders/leverage `/fapi` mutations remain missing |
| Public `/fapi/v1/exchangeInfo` | ✅/◐ | Perp symbols, contract type, status, filters and the BFF target/lifecycle extensions; `orderTypes` advertises STOP/TAKE_PROFIT* that `/fapi/v1/order` rejects (known gap) |
| Public `/fapi/v1/depth`, `trades`, `historicalTrades`, `aggTrades`, `klines`, `continuousKlines`, `ticker/*`, `bookTicker`, `fundingRate`, `fundingInfo`, `openInterest`, `openInterestHist` | ✅/◐ | BFF serves depth/trades/historicalTrades/aggTrades/klines/ticker/24hr/ticker/bookTicker/premiumIndex/fundingRate/openInterest (depth capped at 200 levels; fundingRate is the latest mark observation; klines proxy market-data history); market data serves `premiumIndex`/`indexPriceKlines`/`markPriceKlines`; `continuousKlines`, `fundingInfo` and `openInterestHist` remain missing |
| WS `aggTrade`, `miniTicker`/`ticker` (all-market), `forceOrder`/`!forceOrder@arr`, `compositeIndex`, `continuousKline`, `contractInfo`, `assetIndex`, `!markPrice@arr` | ◐ | Hub has `trade`, `bookTicker`, `depth`, `kline`, `markPrice` and all-market `!miniTicker@arr`/`!ticker@arr`; no aggregate, liquidation/force-order, composite-index, continuous-contract or asset-index streams |
| WS kline interval catalogue | ◐ | Default `1s`/`1m`; Binance USDⓈ-M exposes the wider interval set and continuous-contract klines |
| Order types `STOP`, `STOP_MARKET`, `TAKE_PROFIT`, `TAKE_PROFIT_MARKET`, `TRAILING_STOP_MARKET` | ◐/✗ | Perp intents accept limit/market; TP/SL are ledger conditional orders, not `/fapi` order types; `exchangeInfo` still advertises STOP/TAKE_PROFIT* while `/fapi/v1/order` rejects them; no trailing stop |
| Position mode / multi-assets / cross margin | ✗ | V1 is isolated margin only |
| Binance auth/weights/error codes/testnet | ◐/✗ | Demo BFF (no signed `/fapi` surface or testnet host); unified request-weight and order-count headers/limits/`rateLimit/order` are implemented across `/fapi/v1` |

### 9.3 Options gaps

| Binance surface | Current | Gap / impact |
|---|---|---|
| `ping`, `time`, `exchangeInfo`, `depth`, `trades`, `klines`, `mark`, `ticker`, `index`, `openInterest`, `exerciseHistory` | ✅ | Implemented subset |
| `GET /eapi/v1/historicalTrades` | ✅/◐ | Retained engine event window with `fromId`/`limit`, oldest-first; an older archive lookup is not implemented |
| `POST /eapi/v1/transfer` | ✗ | Collateral transfer exists only as BFF `/api/v1/wallet/transfer` |
| Block trade endpoints (`/eapi/v1/block/order/create`, `/block/order/execute`, `/block/order/orders`, `/block/user-trades`) | ✗ | No block-trade surface |
| `marginAccount`/`account`, `position`, `order` (POST/DELETE/GET), `openOrders`, `historyOrders`, `userTrades`, `batchOrders` (POST/DELETE), `allOpenOrders`, `allOpenOrdersByUnderlying`, `commission`, `exerciseRecord`, `bill`, `listenKey` | ✅ | Implemented |
| `newOrderRespType`, `clientOrderId`, `reduceOnly`, `postOnly`, `timeInForce` | ✅/◐ | Implemented subset; field-level parity should be checked per endpoint |
| `isMmp` (market-maker protection) order flag | ✗ | `margin_mode: market_maker` exists on native intents, but the `/eapi/v1/order` `isMmp` flag is not implemented |
| WS `<symbol>@index` (Binance options index stream) | ✗ | Hub serves `!index@arr`; no `<underlying>@index`/`<symbol>@index` alias |
| WS `<underlying>@trade` aggregated across contracts | ✗/◐ | Per-contract `<symbol>@optionTrade`/`@trade` is served; no underlying-wide aggregate trade stream |
| WS `<symbol>@optionTrade`, `<symbol>@depth*`, `<symbol>@bookTicker`, `<symbol>@optionTicker`, `<underlying>@optionMarkPrice`, `!index@arr`, `!optionSymbol` | ✅/◐ | Implemented, with aliases (`@trade`, `@ticker`, `@markPrice`, `!index`, `!symbol`); `optionMarkPrice` field names differ from Binance (see below) |
| Options depth speed `@depth@500ms` | ✗ | Hub accepts `100ms`/`1000ms` (plus the `optionDepth` alias); Binance Options uses `100ms`/`500ms` |
| Options kline interval catalogue | ◐ | Default `1s`/`1m`; Binance Options exposes a wider interval set |
| `optionMarkPrice` field names | ◐ | Binance uses `e:"markPrice"`, `b/a` bid/ask IV, `d/t/g/v` Greeks, `hl/ll/vo/rf/P`; our frame uses `e:"optionMarkPrice"`, `iv/bidIv/askIv`, `delta/theta/gamma/vega/rho`, `im/mm` and has no `hl/ll/vo/rf/P` aliases |
| `optionOpenInterest` / `!optionSymbol` WS | ➕/◐ | These are product extensions, not part of the Binance Options public stream set |
| Private WS `/private/stream` events | ✅/◐ | `SNAPSHOT`, `OVERVIEW_PATCH`, `ORDER_TRADE_UPDATE`, `ACCOUNT_UPDATE`, `GREEK_UPDATE`, `RISK_LEVEL_CHANGE` implemented with `seq`/`fid` dedupe and reconnect cursor replay (`afterSeq`/`RESYNC`); path/transport and exact Binance schemas still differ from `fstream` `/private` |
| Per-endpoint Binance request weights, exact error codes, `recvWindow` behavior | ◐ | A per-minute budget and a code subset exist; not full per-endpoint parity |
| Binance WebSocket API / testnet / block-trade/MMP APIs | ✗ | Not implemented |

### 9.4 Cross-cutting gaps

- **Demo order-query scoping:** `/api/v3/order` and `/fapi/v1/order` lookups by `orderId` do not
  verify that `userId` owns the order; lookups by `origClientOrderId` are user-scoped. The
  functional suite pins this gap in `API-CON-06`; protect the BFF at the gateway until fixed.
- **Fill-history PnL projection:** `/fapi/v1/userTrades` `realizedPnl` and `/fapi/v1/income`
  `REALIZED_PNL` replay the retained fill window from a flat position. For an account with a
  pre-existing position (for example user `1000`), they can differ from
  `/api/v1/perp/account` `position.realized_pnl`, which uses the ledger's weighted entry price.
  The functional suite pins both values in `API-SMOKE-01`.
- **Authentication:** only options `/eapi/v1` private routes validate HMAC keys. Spot `/api/v3` is an
  unsigned demo adapter and the native `/api/v1` surface trusts `user_id`. There is no API-key,
  RSA/Ed25519, account/sub-account or permission model for spot/perp.
- **Routing and host layout:** Binance serves spot on `api.binance.com`, USDⓈ-M on
  `fapi.binance.com` with the 2026 `/public`, `/market`, `/private` WebSocket split, and options on
  `eapi.binance.com`/`fstream.binance.com`. The lab exposes a single BFF origin and one market-data
  service; no testnet or exchange-host aliases.
- **WebSocket API:** Binance's request/response trading API (`order.place`, `order.cancel`,
  `order.status`, user-data subscription) is not implemented; only stream subscriptions are.
- **Rate limits and telemetry:** Binance exposes per-endpoint weights, order-count limits,
  `X-MBX-USED-WEIGHT-*`, `X-MBX-ORDER-COUNT-*` and retry hints. The lab BFF now has one shared
  per-identity limiter across spot/perp/options with weight and 10s/1m order-count headers,
  `429`/`418` + `Retry-After`/`retryAfterMs`, `/api/v3/rateLimit/order` and
  `/fapi/v1/rateLimit/order`; the limits/weights are documented lab defaults (2,400/min,
  300/10s, 1,200/min; request-based order counting), not a byte-for-byte copy of Binance's
  per-endpoint weight table or order-count decrement telemetry.
- **Symbol/ID conventions:** Binance uses uppercase symbols and its own order IDs. Spot/perp BFF
  targets are lowercase target ids; options use the canonical symbol, while native internal ids
  stay in target files. `orderId` in the spot adapter is the engine sequence.
- **Field-level parity:** Binance endpoints have exact field names, enum spellings, nullability and
  pagination rules. The native BFF shapes differ, and several `/eapi`/`/api/v3` endpoints are
  projections rather than byte-for-byte clones.
- **Private spot/perp data:** balances push over `/api/v1/private/assets`, raw match events over
  `/api/v1/private/events`, and normalized `executionReport` / `ORDER_TRADE_UPDATE` /
  `ACCOUNT_UPDATE` frames over the unified private socket with listen-key or legacy `user_id`
  authentication. The demo listen-key routes are unsigned for spot/perp; margin calls, account
  config updates, trade-lite events and some REST-only mutations remain missing.

### 9.5 Priority

| Priority | Gap |
|---|---|
| **P0** | Perp `/fapi/v1` order/account/position/leverage surface and full perp order/fill user-data stream; spot order/fill user-data stream and `/api/v3` auth/account/order completeness; public market-data paths under Binance `/api/v3`/`/fapi` shapes; options `historicalTrades`, `/eapi/v1/transfer`, block trades and `isMmp` |
| **P1** | Spot WS `aggTrade`/mini-ticker/ticker/avg-price/`!bookTicker` (all-market `!miniTicker@arr`/`!ticker@arr` are landed); futures `forceOrder`/funding/OI/ticker/aggregate streams; options `<symbol>@index` and underlying aggregate trade; exact Binance weights/error codes/headers; Binance private WS routing |
| **P2** | WebSocket trading API, testnet host separation, sub-account/permission model, exact field/nullability/pagination parity, and Binance order-count telemetry |

A practical compatibility layer can sit in front of the BFF: translate Binance paths/auth/fields,
keep the internal target ids, and map the native ledger-only `202` intent to Binance's synchronous
order response. The current API is intentionally a **native product API with Binance-shaped
subsets**, not a drop-in Binance replacement.

## 10. Related documents

- [API.md](./API.md) — engine internal Actix/gRPC API, admin/console and read keys.
- [MATCH_RESULTS.md](./MATCH_RESULTS.md) — replicated match-event log, cursors and streaming.
- [MARKET_DATA_WEBSOCKET.md](./MARKET_DATA_WEBSOCKET.md) — public hub design, conflation, limits.
- [spot/FEE_DEDUCTION.md](./spot/FEE_DEDUCTION.md) — freeze and fee semantics.
- [perp/PERPETUAL_MVP.md](./perp/PERPETUAL_MVP.md), [perp/MARK_PRICE.md](./perp/MARK_PRICE.md).
- [options/OPTIONS_BINANCE_API.md](./options/OPTIONS_BINANCE_API.md),
  [options/OPTIONS_WEBSOCKETS.md](./options/OPTIONS_WEBSOCKETS.md),
  [options/OPTIONS_TRADING_UI.md](./options/OPTIONS_TRADING_UI.md).
- [../order_system/README.md](../order_system/README.md),
  [../market_data_system/README.md](../market_data_system/README.md).
