# Product API reference — Spot, Perpetual and Options

This is the product-facing API map for the three markets served by one order-entry BFF:

| Product | BFF REST | Binance-compatible REST | Public WebSocket | Private user data |
|---|---|---|---|---|
| **Spot** | `/demo/api/*` | `/api/v3/*` (demo subset) | `/ws`, `/ws/<stream>`, `/stream` | `/demo/api/private/stream` balances, match events and normalized `executionReport` frames plus REST state; no userDataStream key |
| **Perpetual** | `/demo/api/*`, `/demo/api/perp/*` | no Binance `/fapi/v1` order API; `/fapi/v1/premiumIndex`, `/fapi/v1/indexPriceKlines` and `/fapi/v1/markPriceKlines` are served by market data | same public hub, including `<symbol>@markPrice` | `/demo/api/private/stream` balances, match events and normalized `ORDER_TRADE_UPDATE`/`ACCOUNT_UPDATE` frames plus REST state/positions/conditionals; no listenKey |
| **Options** | `/options/v1/*` | `/eapi/v1/*` | public hub plus `optionMarkPrice`/`optionTicker`/`optionOpenInterest`/`!index@arr`/`!optionSymbol`; `/market/stream` and `/public/stream` aliases | `/private/stream` (listen key) |

Deep dives:

- Spot ledger/fees: [`spot/FEE_DEDUCTION.md`](./spot/FEE_DEDUCTION.md), [`spot/IN_MEMORY_ASSET_MANAGEMENT.md`](./spot/IN_MEMORY_ASSET_MANAGEMENT.md).
- Perpetual product: [`perp/PERPETUAL_MVP.md`](./perp/PERPETUAL_MVP.md), [`perp/MARK_PRICE.md`](./perp/MARK_PRICE.md), [`perp/LIQUIDATION_AND_FUNDING.md`](./perp/LIQUIDATION_AND_FUNDING.md).
- Options wire contract: [`options/OPTIONS_BINANCE_API.md`](./options/OPTIONS_BINANCE_API.md), [`options/OPTIONS_WEBSOCKETS.md`](./options/OPTIONS_WEBSOCKETS.md).
- The BFF itself: [`../order_system/README.md`](../order_system/README.md).
- The market-data hub: [`../market_data_system/README.md`](../market_data_system/README.md), [`MARKET_DATA_WEBSOCKET.md`](./MARKET_DATA_WEBSOCKET.md).

The engine's internal Actix/gRPC API is documented separately in [`API.md`](./API.md). The product APIs below are the browser/partner-facing surface and never require direct access to an engine or ledger port.

Status: current implementation, 2026-12-15. Spot/perp publish balances, match events and normalized `executionReport`/`ORDER_TRADE_UPDATE`/`ACCOUNT_UPDATE` frames over one `/demo/api/private/stream` desk socket (`/demo/api/private/assets` remains the wallet-only balance socket); options has the complete private `/private/stream` user-data stream. The desk sockets share one adaptive asset poll per `(target,user)`, one match-event watcher per target and a per-user socket limiter, and the options stream sends a bounded 50-order `SNAPSHOT` once then changed-section `OVERVIEW_PATCH` frames with a 4,096-byte single-order regression ceiling. The BFF `/metrics` exposes the private-hub gauges. A page keeps one public `/md/ws` (or the `/mdopt/ws` options-cell fallback) and one private socket; only the live browser tab holds them. The demo BFF trusts `user_id` for spot/perp, so a production gateway must supply authentication and authorization. Binance compatibility is subset/projection-based, not drop-in; read [§9](#9-compatibility-summary-and-gaps) before pointing a Binance SDK at these endpoints.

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
  `btcusdt-perp`). The order BFF's `/demo/api/backends` and `/demo/api/state` return the configured
  target list.
- **Options** requests prefer `symbol=<canonical option symbol>` (for example
  `QQQ-261225-600-C`). `target=` remains accepted for target files and operator scripts; responses
  and status URLs use the public symbol, never the lowercase internal target id
  (`qqq-600c`).
- Spot, perpetual and options have separate engines, books and ledgers. A product's target id is
  **not** interchangeable with another product's target id.

### 1.1 Reference ports

| Service | Typical lab address |
|---|---|
| Order BFF (REST + private WS + demo UI) | `127.0.0.1:24300` |
| Market data (public WS, `/klines`, discovery) | `127.0.0.1:24800` |
| Spot engine | `127.0.0.1:21001` (gRPC peer port `+1000`) |
| Perpetual engine | `127.0.0.1:21002` (gRPC peer port `+1000`) |
| Options engine (one per contract in the lab) | `127.0.0.1:21201…` |
| Options ledger API | `127.0.0.1:7400` (gRPC) |
| Perpetual ledger API | `127.0.0.1:7200` (gRPC) |

The BFF and market data are the only services a browser or external client should call. Engine and
ledger ports are internal trusted-service endpoints.

### 1.2 Live target metadata

`/demo/api/backends` and the `backends` block of `/demo/api/state` carry the operator's
`LiveContract` projection on every target. `/demo/api/state` accepts `include_backends=false` for
a poller that already holds the catalog; the terminal reads `/demo/api/backends` once and sends
that flag on its initial/after-write/event-triggered state reads. Spot/perp targets use the same fields; options targets
add the family projection used to gate a chain refresh:

| Field | Product | Meaning |
|---|---|---|
| `phase` | all | `trading`, `close_only`, `settling`, `expired`, `settled`, `delisted`, `unavailable`, …. For a ledger-enforced spot target the BFF overlays the replicated ledger close-only gate: a closed gate reports `close_only`, and an unreadable gate reports `unavailable` instead of claiming `trading`. |
| `chain_revision` | options | Monotonic per-family chain revision; the terminal re-seeds the chain only when it changes |
| `group` | options | LiveContract family name (`QQQ-261225`) |

Every field is omitted when empty/zero, so a target file that predates the `LiveContract`
projection serializes without them and the consumer keeps the legacy behaviour. The options target
catalog also carries a root `catalogRevision` (monotonic across reloads) and per-family
`chainRevision`; the BFF, dispatcher and ingestor reject a reverted catalog revision. Because the
desk state poll stays event-driven (there is no periodic `/demo/api/state` read), the terminal
refreshes lifecycle metadata every 5 s while Spot, Perpetual or Options is live from the compact
`GET /demo/api/target-phases` endpoint:

```json
{"schema_version":3,"catalog_revision":44,
 "targets":[{"id":"QQQ-261225-600-C","product":"options","phase":"close_only",
             "chain_revision":44,"group":"QQQ-261225"}]}
```

The endpoint omits labels, engine/ledger addresses and option terms; it always serializes
`phase`/`chain_revision`/`group` (empty/zero when unprojected) so a refresh can clear an old value.
Merging it into the loaded catalog changes only those lifecycle fields, so the chain snapshot is
not torn down when a target moves `feed_pending` → `trading` or `trading` → `close_only`. Newly
hot-added targets still arrive through the full catalog refresh.

An options target in `close_only`, `settling`, `expired`, `settled` or `delisted` is close-only for
new risk: the BFF returns `400 options_contract_not_trading` for a non-reduce-only placement before
it reserves collateral or writes an intent. Cancels and reduce-only orders remain available. The
`feed_pending` (market data not ready) is also allowed: the engine and ledger are live, and the
ledger's replicated close-only/last-trade gate remains authoritative (a short still needs a fresh
mark). The BFF and terminal share the same risk-phase set
(`""`, `trading`, `listed`, `ready`, `feed_pending`); `announced`/`initializing` (no active
deployment, engine not ready or ledger contract not applied) remain non-tradeable.

For a ledger-enforced spot target, the BFF overlays the ledger's replicated close-only gate
(`GetTargetStatus`, cached for 500 ms) onto every phase surface: `/demo/api/backends`,
`/demo/api/target-phases`, `/demo/api/state`, and `/api/v3/exchangeInfo` (`status: BREAK`,
`isSpotTradingAllowed: false`) report `close_only` while the gate is closed and `unavailable` when
the gate cannot be read. The terminal shows a “Trading unavailable / close-only” banner in the
ticket, disables new spot Buy/Sell entry (and new perp risk except reduce-only closes), and maps
`409 ledger_rejected` `target_closed` to “This market is temporarily closed for new orders.
Existing orders can still be cancelled.” A perp target's phase remains metadata for its
ledger/mark checks; the ticket enforces the same phase gate. The phase smoke test in
`order_system/src/ledger_order_entry_test.rs` asserts that `phase=trading` implies the ledger
accepts a minimum order and that closing the gate surfaces `close_only`/`BREAK` and rejects a new
order with `target_closed`.

---

## 2. Common conventions

### 2.1 Decimal values

Prices, quantities, notionals, fees, margin and balances are **exact decimals** carried as JSON
strings. The engine uses 18-scale fixed-point integers; the JSON never uses a binary float. Send
`"100"`, `"0.001"`, `"640.25"`; do not send `1e-3` or a JSON number for a price/quantity.

The BFF and the engine reject values with more fractional digits than the replicated symbol config
allows. Tick/lot rules come from `GET /api/v3/exchangeInfo` (spot),
`GET /fapi/v1/exchangeInfo` (perpetual) or `GET /eapi/v1/exchangeInfo` (options). The terminal
uses those three Binance-shaped documents as its tradeable-product catalog and falls back to the
BFF's `/demo/api/backends` when an older BFF omits the target extensions.

### 2.2 Time

All times are Unix milliseconds (`E`, `T`, `tsMs`, `expiryTs`, `created_ms`, …). Event order in the
engine is log order `(log_index, ordinal)`, not wall-clock order. `/events` cursors use that pair.

### 2.3 IDs and idempotency

| ID | Scope | Notes |
|---|---|---|
| `orderId` / `sequence` | one engine book | The engine sequence; keep it for cancel/amend and event correlation. |
| `intent_id` | one ledger/cell | The durable intent id returned by a ledger-only placement. |
| `client_order_id` / `newClientOrderId` | one ledger cell | Idempotency key. Retry the **same** key after a timeout; never use a new key after a durable reservation. |
| `transfer_id` | one bridge ledger | Durable collateral-transfer id. |
| `client_transfer_id` | per user/client | Idempotency key for a wallet transfer. |

The BFF returns `202 Accepted` with a `status_url` when the ledger owns the write asynchronously.
Poll that URL until the state is terminal or `open`; do not resubmit with a new client key.

### 2.4 HTTP status and errors

Native BFF routes use:

```json
{"error":{"kind":"bad_request","message":"…","leader_addr":null,"leader_id":null}}
```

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

Binance-compatible routes (`/api/v3/*`, `/eapi/v1/*`) use the Binance error object
`{"code":-1001,"msg":"…"}` (see the options API document for the code table).

### 2.5 Demo auth and browser safety

- `/demo/api/*` is a **demo** API. Mutations require an `X-Demo-Action: submit` header (or the demo
  UI's equivalent) and refuse cross-origin browser requests. There is no user authentication in
  the BFF; a `user_id` selects the demo account.
- `/api/v3/*` is a local unsigned adapter: `X-MBX-APIKEY`, `timestamp`, `recvWindow` and
  `signature` are accepted but ignored. The account is selected with `userId` (default `0`).
- `/eapi/v1/*` private routes require `X-MBX-APIKEY` plus HMAC-SHA256
  `timestamp`/`recvWindow`/`signature`; `--options-api-allow-user-id` is the explicit demo fallback.
- The BFF is intended behind a gateway that owns TLS, authentication and rate limiting. Do not
  expose `/demo/api/*` or the internal engine/ledger ports directly to the public internet.

### 2.6 Pagination and bounds

| Surface | Bound |
|---|---|
| `/demo/api/state` | one bounded per-user snapshot (up to 200 orders/stops) per depth; cached for 1 s |
| `/demo/api/book` | 200 rows per response |
| `/demo/api/events` | page limit 1–1000 |
| `/demo/api/orders/batch` | up to 64 intents |
| `/demo/api/orders/cancel/batch` | up to 128 cancels |
| `/options/v1/chain` | bounded chain page (limit/offset/expiry/right) |
| `/options/v1/orders` | 1–512 rows |
| `/options/v1/overview` | one ledger-wide snapshot (200 orders, 64 transfers) |
| `/eapi/v1` depth | 1–1000 levels |
| Public WS | 1,024 streams per connection, one symbol stream set per subscription |

---

## 3. Spot BFF

Base path: `http://<bff>/demo/api`. Mutations require `X-Demo-Action`.

### 3.1 Routes

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/backends` | Configured targets and product metadata |
| `GET` | `/target-phases` | Compact target `id`/`phase`/`chain_revision`/`group` snapshot for periodic refresh |
| `GET` | `/state?target=…&depth=…&user_id=…&include_backends=false` | Per-user spot/perp state: book, own orders/stops, freeze, perp overlay/positions, node health; the target catalog is included unless `include_backends=false` |
| `GET` | `/assets?target=…&user_id=…` | Ledger-backed balances (`asset`, `free`, `locked`) |
| `GET` | `/book?target=…&depth=…` | Full book view (bids/asks/stops, capped) |
| `GET` | `/events?target=…&after_log_index=…&after_ordinal=…&limit=…` | Replicated match-event cursor page |
| `POST` | `/orders` | Place one spot/perp order |
| `POST` | `/orders/batch` | Place up to 64 same-target orders |
| `GET` | `/orders/{intent_id}?target=…` | Durable ledger intent status |
| `POST` | `/orders/cancel` | Cancel by `side` + `price` + engine `sequence` |
| `POST` | `/orders/cancel/batch` | Up to 128 cancels |
| `POST` | `/orders/amend` | Amend a resting order/stop |
| `POST` | `/freeze` | Estimate freeze/settlement for a hypothetical order |
| `POST` | `/symbol?target=…` | Configure the one symbol before trading (operator/demo) |
| `POST` | `/wallet/transfer` | Spot ↔ perp/options collateral transfer |
| `GET` | `/wallet/transfers?user_id=…` | Merged transfer history |
| `GET` | `/health`, `/ready` (BFF root, not `/demo/api`) | BFF liveness/readiness |

The spot and perpetual BFF share the same place/cancel/amend/state shapes. The product comes from
the target (`product: "spot"` or `"perpetual"`).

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
| `type` | `Limit`, `Market`, `Ioc`, `Fok`, `PostOnly`, stop/market-to-limit/trailing/peg variants supported by schema v11 |
| `tif` | `GTC`, `IOC`, `FOK`, `GTD`, `Day`; `expiry_ms` for GTD |
| `volume_unit` | `base` or `quote` (spot pairs with a quote-volume UI) |
| `price` | Required for limit/stop-limit; market orders use a reference quote price for the hold |
| `stop_price` | Non-zero starts a parked stop; a stop child never rests |
| `display_volume` | Iceberg visible tranche |
| `client_order_id` | Idempotency key; keep it under 128 bytes |
| `wait_ms` | Optional per-request wait for the ledger bind (`0..=300000`) |

Spot examples:

```sh
# ledger-only spot placement; 202 with a durable intent status URL
curl -s -X POST http://127.0.0.1:24300/demo/api/orders \
  -H 'Content-Type: application/json' -H 'X-Demo-Action: submit' \
  -d '{"target":"gbpusd","user_id":7,"side":"Buy","type":"Limit","tif":"GTC","price":"1.25","volume":"100","client_order_id":"spot-1","wait_ms":0}'

# follow the durable intent
curl -s 'http://127.0.0.1:24300/demo/api/orders/<intent_id>?target=gbpusd'

# cancel the resting order by engine sequence
curl -s -X POST http://127.0.0.1:24300/demo/api/orders/cancel \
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

### 3.3 State and balances

`GET /demo/api/state` returns:

- `target`, `product`, `backend` (configured target) and `backends` (all targets; omitted when
  `include_backends=false`);
- `symbol` config, `book`, own `orders`/`stops`, `events` and node health;
- for a perp target, a `perp` block with positions, conditionals, transfers and instrument risk;
- a user-specific bounded snapshot, not a clone of the full book.

`GET /demo/api/assets` returns:

```json
{
  "schema_version": 3,
  "target": "gbpusd",
  "user_id": 1,
  "enforced": true,
  "ledger": true,
  "source_target": "gbpusd",
  "balances": [{"asset":"GBP","free":"1000","locked":"0"}]
}
```

### 3.4 Binance-compatible spot `/api/v3`

The BFF also exposes a small adapter for clients that already use Binance conventions. It never calls
Binance and uses no Binance credentials; the demo is unsigned and `userId` selects the account.

| Method | Path | Notes |
|---|---|---|
| `POST` | `/api/v3/order` | `symbol`, `side`, `type`, `quantity`/`quoteOrderQty`, `price`, `stopPrice`, `timeInForce`, `goodTillDate`, `icebergQty`, `newClientOrderId`, `newOrderRespType`, `userId` |
| `DELETE` | `/api/v3/order` | `symbol` plus `orderId` or `origClientOrderId` |
| `GET` | `/api/v3/order` | `symbol` plus `orderId` or `origClientOrderId` |
| `GET` | `/api/v3/openOrders` | Optional `symbol`; all spot targets otherwise |
| `GET` | `/api/v3/account` | Ledger balances; optional `symbol` |
| `GET` | `/api/v3/exchangeInfo` | Replicated symbol filters |
| `GET` | `/api/v3/time` | Server time in ms |

Supported order types: `LIMIT`, `MARKET`, `STOP_LOSS`, `STOP_LOSS_LIMIT`, `LIMIT_MAKER`;
`TAKE_PROFIT*` is rejected. `orderId` is the engine sequence; `newClientOrderId` is the shared
idempotency key. A pending dispatcher result is `-1001` with the durable intent in `data`; retry with
the same `newClientOrderId`.

---

## 4. Perpetual BFF

A perpetual target uses the same `/demo/api` place/cancel/amend/state routes with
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
| `GET` | `/demo/api/perp/positions?target=…&user_id=…` | Isolated-margin positions, size, entry, mark, uPnL, margin, liquidation price |
| `POST` | `/demo/api/perp/conditional` | Place a mark-trigger TP/SL conditional; `202` + `status_url` |
| `GET` | `/demo/api/perp/conditionals?target=…&user_id=…&limit=…` | Conditional list |
| `GET` | `/demo/api/perp/conditionals/{order_id}` | One conditional |
| `POST` | `/demo/api/perp/conditionals/{order_id}/cancel` | Cancel a conditional |
| `GET` | `/demo/api/state?target=…&user_id=…` | The `perp` block: positions, conditionals, transfers, risk |
| `POST` | `/demo/api/wallet/transfer` | Spot ↔ perp collateral bridge |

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

The trigger is the **mark price**, not the last trade. A stale/unhealthy mark or an out-of-band limit
price is rejected before the ledger reservation (`503 perp_mark_stale`/`perp_mark_unhealthy`/
`perp_mark_unavailable`, `400 perp_price_band`). A perp-ledger read rejected over the per-cell read
budget returns `429 perp_read_budget` (the ledger's `RESOURCE_EXHAUSTED` + `retry-after-ms` hint);
retry after the hint or reduce polling. A price or volume that is not an exact multiple of
the instrument `price_tick`/`qty_step` is also rejected with `400` before the hold or durable
intent; the message names the tick/step (for example, `amount must be a multiple of the 0.0001 BTC
step`). The BFF uses `perpMarkAddr` when configured.

### 4.2 Public perpetual market data

The public market-data service serves the perp mark/index projection:

- `<symbol>@markPrice` / `<symbol>@markPrice@1s` — mark, index, funding rate, next funding time and
  additive health/source fields;
- `GET /fapi/v1/premiumIndex` — the latest public mark/index/funding view;
- `GET /fapi/v1/indexPriceKlines`, `GET /fapi/v1/markPriceKlines` — historical index/mark klines;
- the same `trade`/`bookTicker`/`depth`/`kline` streams as spot for the perp engine symbol.

There is **no** Binance-compatible `/fapi/v1` order API in this build. Perp orders use the BFF
`/demo/api/orders` routes with a perp target; clients that need a `/fapi` order surface need an
adapter.

### 4.3 Perp private data

The perp collateral balance is pushed over the private assets socket and match events over the
private events socket (see §7.3); the terminal no longer polls `/demo/api/assets` or
`/demo/api/events` for a perp target. Positions, conditionals and orders remain REST reads
(`/demo/api/state`, `/perp/positions`, `/perp/conditionals`). There is no Binance-style perp
order/fill user-data stream in this build.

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
| `GET` | `/options/v1/chain?symbol=…&expiry_ts=…&right=…&limit=…&offset=…` | Bounded pricer chain page with marks/IV/Greeks/OI/volume. `symbol` selects the ledger/pricer cell; the page is underlying-wide and does not change when another contract is selected. When the target catalog carries `optionsExpiryTs`/`optionsStrike`/`optionsRight`, the terminal builds the chain locally and calls this only once at page load to seed last/OI/volume; it is not polled. |
| `GET` | `/options/v1/mark?symbol=…` | Mark/IV/Greeks/stress IM/MM and price limits; pricer first, replicated ledger fallback |
| `GET` | `/options/v1/overview?user_id=…[&symbol=…]` | One ledger-wide snapshot: account, positions, orders, transfers, settlements, aggregate risk; `symbol` selects the cell when several are configured |
| `GET` | `/options/v1/state?symbol=…&user_id=…` | One contract's account/position context (compatibility/focused reads) |
| `GET` | `/options/v1/account?symbol=…&user_id=…` | Collateral account |
| `GET` | `/options/v1/positions?symbol=…&user_id=…` | Signed positions |
| `GET` | `/options/v1/margin?symbol=…&user_id=…` | Account risk/margin view |
| `GET` | `/options/v1/margin/quote?symbol=…&user_id=…&side=…&price=…&volume=…&leverage=…&margin_mode=…` | Exact stress-margin/premium quote and risk epoch |
| `GET` | `/options/v1/settlement?symbol=…&user_id=…` | Contract settlement record |
| `GET` | `/options/v1/orders?symbol=…&user_id=…&open=…&limit=…` | Ledger-wide order history/open orders |
| `POST` | `/options/v1/orders` | Durable premium/IM intent; `202` + status URL |
| `GET` | `/options/v1/orders/{id}?symbol=…` | Intent/engine-order projection |
| `DELETE` | `/options/v1/orders/{id}?symbol=…` | Replicated cancel intent; `202` |
| `POST` | `/options/v1/orders/{id}/amend?symbol=…` | Replicated amend + hold delta; `202` |
| `POST` | `/options/v1/orders/cancel-all` | Cancel every open order for a user |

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
the target's projected `phase` is close-only/settling or the ledger contract is not accepting new
risk; reduce-only cancels/orders continue. Response `202`:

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

The terminal applies the private stream's connect `SNAPSHOT`, then only the changed sections in
each `OVERVIEW_PATCH`, as its account/position/order source and uses the public `optionMarkPrice`
stream for marks; `/options/v1/overview` is the first-paint and disconnected fallback, not a
recurring poll. The older per-target state fan-out is not the API contract.

### 5.2 Binance-compatible `/eapi/v1`

The options BFF serves a signed Binance-options subset:

- **public**: `ping`, `time`, `exchangeInfo`, `depth`, `trades`, `klines`, `mark`, `ticker`, `index`,
  `openInterest`, `exerciseHistory`;
- **private**: `marginAccount`/`account`, `position`, `order` (POST/DELETE/GET), `openOrders`,
  `historyOrders`, `userTrades`, `batchOrders` (POST/DELETE), `allOpenOrders`,
  `allOpenOrdersByUnderlying`, `commission`, `exerciseRecord`, `bill`, `listenKey`
  (POST/PUT/DELETE).

Private routes require `X-MBX-APIKEY` plus `timestamp`/`recvWindow`/`signature` HMAC-SHA256.
`--options-api-allow-user-id` is a demo-only fallback. The per-minute `REQUEST_WEIGHT` budget
returns `429` with `Retry-After` and `X-MBX-USED-WEIGHT-1M`. The full field/schema/error contract,
including deviations, is [`OPTIONS_BINANCE_API.md`](./options/OPTIONS_BINANCE_API.md).

---

## 6. Public market-data WebSocket

The market-data service is the single public WebSocket hub for all three products. The BFF does not
proxy market data in production; the terminal's `/md/*` and `/mdopt/*` routes are same-origin nginx
proxies to this service.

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

### 6.2 Spot and perpetual streams

| Stream | Payload highlights |
|---|---|
| `<symbol>@trade` | `e`, `E`, `s`, `t`, `p`, `q`, `T`, `m`; no fees/log indices |
| `<symbol>@bookTicker` | `u`, `s`, `b`, `B`, `a`, `A` |
| `<symbol>@depth@100ms`/`@1000ms` | diff depth `U`..`u`, absolute levels |
| `<symbol>@depth5`/`10`/`20`(`@100ms`/`@1000ms`) | partial book `lastUpdateId`, `bids`, `asks` |
| `<symbol>@kline_1s`/`@kline_1m` | `e`, `E`, `s`, `k.{t,T,s,i,o,c,h,l,v,n,x,q}` |
| `<symbol>@markPrice`/`@markPrice@1s` | perp mark/index/funding (`e: markPriceUpdate`, `p`, `i`, `P`, `r`, `T`, `epoch`, `healthy`, `reason`, `sources`) |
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
| `!index@arr` | `[{"e":"indexPriceUpdate","E","s","i","p"}]` |
| `!optionSymbol` | contract phase (`ps`: `LISTED`/`TRADING`/`CLOSE_ONLY`/`EXPIRED`/…) |
| `<symbol>@optionTicker` | 24h rolling `b/B/a/A`, `o/h/l/c`, `v/q`, `n`, `w` |
| `<underlying>@optionOpenInterest@<exp>` | `s`, `expiration`, `sumOpenInterest`, `sumOpenInterestUsd`; sequenced per contract (not conflated), so one expiry subscription covers every contract |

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
latest value per connection. The terminal's mark map filters by `contract` and patches the selected
ticket and every visible chain row.

Public REST companions:

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/klines?symbol=…&interval=…&limit=…` | Binance-shaped klines from TDengine (`--history`) |
| `GET` | `/bars?symbol=…&interval=…&since=…` | Native bars with `seq`/`rev` and gap repair |
| `GET` | `/fapi/v1/premiumIndex?symbol=…` | Latest perp index/mark/funding view |
| `GET` | `/fapi/v1/indexPriceKlines`, `/fapi/v1/markPriceKlines` | Historical perp index/mark klines |
| `GET` | `/info`, `/ready`, `/metrics` | Symbol/stream advertisement and health |

A terminal deployment may expose `/md/*` and `/mdopt/*` as same-origin aliases; these are nginx
paths, not a second protocol. Use the service's `/ws`/`/stream` paths when connecting directly.

---

## 7. Private user-data WebSocket (options and assets)

### 7.1 Listen key

```sh
# native demo route (trusts userId; protect it at the gateway)
curl -s -X POST http://127.0.0.1:24300/options/v1/private/listen-key \
  -H 'Content-Type: application/json' -d '{"userId":1}'
# {"listenKey":"…"}

# Binance-compatible route (same store; uses the usual signed /eapi/v1 private auth)
# POST /eapi/v1/listenKey?timestamp=<ms>&signature=<hmac>
```

Keepalive `PUT` resets the 60-minute age; `DELETE` revokes and closes the socket. With
`--nats-url`, keys live in the shared NATS JetStream KV bucket and a cross-replica delete closes
the connection; without it, the process-local fallback is single-replica only.

### 7.2 Connection and events

```
ws://<bff>/private/stream?listenKey=<key>
ws://<bff>/ws/<listenKey>
```

```sh
key=$(curl -s -X POST http://127.0.0.1:24300/options/v1/private/listen-key \
  -H 'Content-Type: application/json' -d '{"userId":1}' | jq -r .listenKey)
websocat "ws://127.0.0.1:24300/private/stream?listenKey=$key"
```

The stream is push-after-commit, not a replay log. A reconnect gets a fresh `SNAPSHOT` on the
socket, then only changed sections as `OVERVIEW_PATCH`; the `SNAPSHOT` carries a bounded **50-order**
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
| `listenKeyExpired` | Key expired; reconnect with a fresh key and resync REST |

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
ws://<bff>/demo/api/private/assets?target=btcusdt-perp&user_id=1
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
`GET /demo/api/assets?target=…&user_id=…` with backoff. All private desk/options sockets share a
per-replica limiter (defaults: 8,192 total, 16 per user); a per-user cap returns `429` with
`Retry-After: 1`, the global cap returns `503`, and a slow consumer whose bounded queue fills is
closed with code `1013`. Idle asset polling backs off from 1 s to 5 s and wakes immediately on a
match event; `/metrics` on the BFF exposes shared-poll/s, changed-frame-ratio, watcher/subscriber
and rejection gauges.

Match events use a separate same-origin socket:

```text
ws://<bff>/demo/api/private/events?target=btcusdt-perp&limit=500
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
`{"e":"ACCOUNT_UPDATE","a":{"B":[…],"P":[…]}}` after the ledger ingestor commits (contracts
without a position are omitted from `P`). The terminal patches open orders and perp positions from
these frames; an unpatched event, reconnect or the 30 s reconcile still reads `/demo/api/state`.
The old 700 ms REST cursor poll is no longer needed; `GET /demo/api/events` remains for snapshots
and non-browser clients, and now accepts `wait_ms` up to 1000.

The terminal uses one multiplexed desk socket for both feeds:

```text
ws://<bff>/demo/api/private/stream?target=btcusdt-perp&user_id=1
```

It carries the same `assets`/`events`/`resync` frame types on one connection.
`/demo/api/private/assets` and `/demo/api/private/events` remain available as
single-purpose endpoints. The options `/private/stream` listen-key socket is a
separate protocol and is opened only while the options view is active, so the
terminal has one public `/md/ws` (or the optional `/mdopt/ws` options-cell
fallback) plus one private socket at a time.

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

Orders and positions are not part of the assets frame; use:

- `GET /demo/api/state?target=…&user_id=…` — own orders/stops, freeze and perp positions;
- `GET /demo/api/perp/positions`, `/demo/api/perp/conditionals` — perp-only reads;
- `GET /demo/api/wallet/transfers` — collateral history.

There is no Binance-style spot/perp order/fill user-data stream in this build; the assets and match
events are product push sockets, not Binance's `executionReport`/`ORDER_TRADE_UPDATE` shapes.

---

## 8. Limits and failure behavior

| Limit | Value/behavior |
|---|---|
| BFF JSON body | 1 MiB |
| Client order key | 128 bytes, `[A-Za-z0-9._:-]` |
| `/demo/api/orders/batch` | 64 intents |
| `/demo/api/orders/cancel/batch` | 128 cancels |
| Options chain | bounded page; `limit`/`offset`/`expiry_ts`/`right` |
| Options orders | 1–512 rows |
| Options `/eapi` weight | per-minute `REQUEST_WEIGHT`; `429` + `Retry-After` + `X-MBX-USED-WEIGHT-1M` |
| Public WS | 1,024 streams/connection; queue/byte budgets; `1013` on slow consumer |
| Event page | 1–1000; long-poll `wait_ms` ≤1000 |
| Engine write admission | 1,024 in-flight per node by default; `429`/`RESOURCE_EXHAUSTED` over the limit |

Failure rules:

- A durable intent (`202`) survives a BFF or dispatcher restart; poll `status_url` and retry with the
  **same** client key.
- A `400` before a ledger reservation consumes no sequence and creates no order.
- A close-only/settling options target rejects a non-reduce-only placement with
  `400 options_contract_not_trading` before reserving premium/IM; cancels and reduce-only orders
  remain.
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
parity.

### 9.1 Spot gaps

| Binance surface | Current | Gap / impact |
|---|---|---|
| `GET /api/v3/ping`, `/time`, `/exchangeInfo`, `GET /account`, `POST/DELETE/GET /order`, `GET /openOrders` | ✅ | Implemented subset |
| `POST /api/v3/order/test` | ✗ | No test-order path; use the demo BFF or a tiny live order |
| `POST /api/v3/order/cancelReplace`, `PUT /api/v3/order/amend/keepPriority` | ✗ | Amend exists only as the custom `/demo/api/orders/amend`; no atomic cancel/replace or keep-priority semantics |
| OCO / order lists (`/api/v3/orderList/oco`, `/allOrderList`, `/openOrderList`) | ✗ | No OCO or contingent order lists |
| `GET /api/v3/allOrders`, `/myTrades`, `/myAllocations`, `/myPreventedMatches` | ✗ | Demo history comes from `/demo/api/state` and the match-event cursor; no Binance trade/allocation pulls |
| `GET /api/v3/depth`, `/trades`, `/historicalTrades`, `/aggTrades`, `/klines`, `/uiKlines`, `/avgPrice` | ✗ on the BFF | The market-data service has `/klines` and WS streams, but not the `/api/v3/*` paths or aggregate/avg-price endpoints |
| `GET /api/v3/ticker/24hr`, `/ticker/price`, `/ticker/bookTicker`, `/ticker/tradingDay`, `/ticker/rollingWindow`, `/rateLimit/order` | ✗ | No Binance ticker/rate-limit reads on the BFF |
| `POST /api/v3/userDataStream`, `PUT/DELETE /api/v3/userDataStream`; WS `executionReport`, `outboundAccountPosition`, `balanceUpdate`, `listStatus` | ◐ | `/demo/api/private/stream` and `/demo/api/private/events` push normalized `executionReport` frames for the queried `user_id` plus `/demo/api/private/assets` balance snapshots; no userDataStream key, outboundAccountPosition or listStatus |
| WS `aggTrade`, `miniTicker`/`!miniTicker@arr`, `ticker`/`!ticker@arr`, `windowTicker`, `!bookTicker`, `avgPrice` | ✗/◐ | Hub has `trade`, `bookTicker`, diff/partial `depth`, `kline` plus engine extensions; no aggregate, mini/ticker, all-market or avg-price streams |
| Kline interval catalogue | ◐ | The engine/hub default is `1s`/`1m`; Binance Spot exposes `1m`–`1M` (and `1s` on newer endpoints) |
| Binance WS API (`order.place`, `order.cancel`, `order.status`, `userDataStream.subscribe`, …) | ✗ | No trading over WebSocket |
| Order types `TAKE_PROFIT`, `TAKE_PROFIT_LIMIT`, OCO/SOR | ✗/◐ | `/api/v3` accepts LIMIT, MARKET, STOP_LOSS, STOP_LOSS_LIMIT and LIMIT_MAKER; TAKE_PROFIT* is rejected |
| HMAC/RSA/Ed25519 API-key auth, `timestamp`, `recvWindow`, `signature` | ✗ | `/api/v3` is an unsigned demo adapter; `userId` selects the account |
| Binance weights, `X-MBX-USED-WEIGHT`, order-count limits, `Retry-After` | ◐/✗ | No Binance spot weight/order-count parity |
| Binance error code table | ◐ | A small adapter code subset; native `/demo/api` uses a custom error envelope |

### 9.2 Perpetual gaps

| Binance surface | Current | Gap / impact |
|---|---|---|
| `POST/DELETE/PUT/GET /fapi/v1/order`, `/order/test`, `/batchOrders`, `/allOpenOrders`, `/countdownCancelAll` | ✗ | Perp orders use `/demo/api/orders`; there is no Binance `/fapi/v1` order surface |
| `GET /fapi/v1/openOrders`, `/allOrders`, `/myTrades`, `/income`, `/commissionRate`, `/forceOrders` | ✗ | Custom `/demo/api/perp/positions` and conditionals; no trade/income/force-order pulls |
| `GET /fapi/v2/account`, `/balance`, `/fapi/v2/positionRisk` | ◐ | Positions/margin are exposed through `/demo/api/perp/positions` and `/demo/api/state`; fields/symbols are not Binance-shaped |
| `POST /fapi/v1/leverage`, `/marginType`, `/positionMargin`, `/positionMode`, `/multiAssetsMargin` | ✗ | Leverage is chosen on the order ticket; no account-level leverage/margin-mode mutation routes |
| `POST/PUT/DELETE /fapi/v1/listenKey`; WS `ACCOUNT_UPDATE`, `ORDER_TRADE_UPDATE`, `MARGIN_CALL`, `ACCOUNT_CONFIG_UPDATE`, `TRADE_LITE` | ◐ | `/demo/api/private/stream` pushes normalized `ORDER_TRADE_UPDATE` and `ACCOUNT_UPDATE` frames for the queried `user_id`; no listenKey, margin-call or config-update stream, and orders/leverage mutations use BFF REST |
| Public `/fapi/v1/exchangeInfo` | ✅ | Perp symbols, contract type, status, filters and the BFF target/lifecycle extensions |
| Public `/fapi/v1/depth`, `trades`, `historicalTrades`, `aggTrades`, `klines`, `continuousKlines`, `ticker/*`, `bookTicker`, `fundingRate`, `fundingInfo`, `openInterest`, `openInterestHist` | ◐/✗ | Only `/fapi/v1/premiumIndex`, `/fapi/v1/indexPriceKlines` and `/fapi/v1/markPriceKlines` are served by market data |
| WS `aggTrade`, `miniTicker`/`ticker` (all-market), `forceOrder`/`!forceOrder@arr`, `compositeIndex`, `continuousKline`, `contractInfo`, `assetIndex`, `!markPrice@arr` | ✗/◐ | Hub has `trade`, `bookTicker`, `depth`, `kline` and `markPrice`; no liquidation/ADL, composite-index, continuous-contract or asset-index streams |
| WS kline interval catalogue | ◐ | Default `1s`/`1m`; Binance USDⓈ-M exposes the wider interval set and continuous-contract klines |
| Order types `STOP`, `STOP_MARKET`, `TAKE_PROFIT`, `TAKE_PROFIT_MARKET`, `TRAILING_STOP_MARKET` | ◐/✗ | Perp intents accept limit/market; TP/SL are ledger conditional orders, not `/fapi` order types; no trailing stop |
| Position mode / multi-assets / cross margin | ✗ | V1 is isolated margin only |
| Binance auth/weights/error codes/testnet | ✗/◐ | Demo BFF; no signed `/fapi` surface or testnet host |

### 9.3 Options gaps

| Binance surface | Current | Gap / impact |
|---|---|---|
| `ping`, `time`, `exchangeInfo`, `depth`, `trades`, `klines`, `mark`, `ticker`, `index`, `openInterest`, `exerciseHistory` | ✅ | Implemented subset |
| `GET /eapi/v1/historicalTrades` | ✗ | Public older-trade lookup missing |
| `POST /eapi/v1/transfer` | ✗ | Collateral transfer exists only as BFF `/demo/api/wallet/transfer` |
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
| Private WS `/private/stream` events | ✅/◐ | `SNAPSHOT`, `OVERVIEW_PATCH`, `ORDER_TRADE_UPDATE`, `ACCOUNT_UPDATE`, `GREEK_UPDATE`, `RISK_LEVEL_CHANGE` implemented; path/transport differs from Binance's `fstream` `/private` routing |
| Per-endpoint Binance request weights, exact error codes, `recvWindow` behavior | ◐ | A per-minute budget and a code subset exist; not full per-endpoint parity |
| Binance WebSocket API / testnet / block-trade/MMP APIs | ✗ | Not implemented |

### 9.4 Cross-cutting gaps

- **Authentication:** only options `/eapi/v1` private routes validate HMAC keys. Spot `/api/v3` is an
  unsigned demo adapter and the native `/demo/api` surface trusts `user_id`. There is no API-key,
  RSA/Ed25519, account/sub-account or permission model for spot/perp.
- **Routing and host layout:** Binance serves spot on `api.binance.com`, USDⓈ-M on
  `fapi.binance.com` with the 2026 `/public`, `/market`, `/private` WebSocket split, and options on
  `eapi.binance.com`/`fstream.binance.com`. The lab exposes a single BFF origin and one market-data
  service; no testnet or exchange-host aliases.
- **WebSocket API:** Binance's request/response trading API (`order.place`, `order.cancel`,
  `order.status`, user-data subscription) is not implemented; only stream subscriptions are.
- **Rate limits and telemetry:** Binance exposes per-endpoint weights, order-count limits,
  `X-MBX-USED-WEIGHT-*`, `X-MBX-ORDER-COUNT-*` and retry hints. The options surface has a
  per-minute budget; spot/perp do not have Binance-equivalent weights or headers.
- **Symbol/ID conventions:** Binance uses uppercase symbols and its own order IDs. Spot/perp BFF
  targets are lowercase target ids; options use the canonical symbol, while native internal ids
  stay in target files. `orderId` in the spot adapter is the engine sequence.
- **Field-level parity:** Binance endpoints have exact field names, enum spellings, nullability and
  pagination rules. The native BFF shapes differ, and several `/eapi`/`/api/v3` endpoints are
  projections rather than byte-for-byte clones.
- **Private spot/perp data:** balances push over `/demo/api/private/assets`, raw match events over
  `/demo/api/private/events`, and normalized `executionReport` / `ORDER_TRADE_UPDATE` /
  `ACCOUNT_UPDATE` frames over either desk socket for the queried `user_id`; a production listen-key
  (`userDataStream`/`listenKey`) flow, margin calls and some REST-only mutations remain missing.

### 9.5 Priority

| Priority | Gap |
|---|---|
| **P0** | Perp `/fapi/v1` order/account/position/leverage surface and full perp order/fill user-data stream; spot order/fill user-data stream and `/api/v3` auth/account/order completeness; public market-data paths under Binance `/api/v3`/`/fapi` shapes; options `historicalTrades`, `/eapi/v1/transfer`, block trades and `isMmp` |
| **P1** | Spot WS `aggTrade`/mini-ticker/ticker/avg-price and all-market streams; futures `forceOrder`/funding/OI/ticker/aggregate streams; options `<symbol>@index` and underlying aggregate trade; exact Binance weights/error codes/headers; Binance private WS routing |
| **P2** | WebSocket trading API, testnet host separation, sub-account/permission model, exact field/nullability/pagination parity, and Binance order-count telemetry |

A practical compatibility layer can sit in front of the BFF: translate Binance paths/auth/fields,
keep the internal target ids, and map the native ledger-only `202` intent to Binance's synchronous
order response. The current API is intentionally a **native product API with Binance-shaped
subsets**, not a drop-in Binance replacement.

## 10. Related documents

- [API.md](./API.md) — engine internal Actix/gRPC API, admin/console and read keys.
- [MATCH_RESULTS.md](./MATCH_RESULTS.md) — replicated match-event log, cursors and streaming.
- [MARKET_DATA_WEBSOCKET.md](./MARKET_DATA_WEBSOCKET.md) — public hub design, conflation, limits.
- [DEMO_ORDER_SYSTEM.md](./DEMO_ORDER_SYSTEM.md) — condensed BFF/WebUI design record (current reference: [`order_system/README.md`](../order_system/README.md)).
- [spot/FEE_DEDUCTION.md](./spot/FEE_DEDUCTION.md) — freeze and fee semantics.
- [perp/PERPETUAL_MVP.md](./perp/PERPETUAL_MVP.md), [perp/MARK_PRICE.md](./perp/MARK_PRICE.md).
- [options/OPTIONS_BINANCE_API.md](./options/OPTIONS_BINANCE_API.md),
  [options/OPTIONS_WEBSOCKETS.md](./options/OPTIONS_WEBSOCKETS.md),
  [options/OPTIONS_TRADING_UI.md](./options/OPTIONS_TRADING_UI.md).
- [../order_system/README.md](../order_system/README.md),
  [../market_data_system/README.md](../market_data_system/README.md).
