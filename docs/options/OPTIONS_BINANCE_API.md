# Options API — Binance-compatible BFF and market data

**Status:** the REST subset is implemented (2026-12-09) in `order_system/src/eapi.rs` (signed
`/eapi/v1`) and `order_system/src/options_api.rs` (native `/options/v1`). This document maps the
current Binance Options API onto the options BFF and market-data service so a client can use the familiar
`/eapi/v1` REST paths and `/market`, `/public`, `/private` WebSocket streams, while the platform
keeps its own options ledger, contract-family engines, pricing/risk and leverage extensions.
Implemented: public `ping`/`time`/`exchangeInfo`/`depth`/`trades`/`historicalTrades`/`klines`/`mark`/`ticker`/`index`/
`openInterest`/`exerciseHistory` and private `marginAccount`/`account`/`position`/order
POST-DELETE-GET/`openOrders`/`historyOrders`/`userTrades`/`batchOrders`/`allOpenOrders`/
`allOpenOrdersByUnderlying`/`commission`/`exerciseRecord`/`bill`/`listenKey`. The
`/private/stream` user-data WebSocket and the public `/market`/`/public` aliases are implemented
for the full #49c scope: order/account/position pushes, listen-key lifecycle, combined streams,
`optionMarkPrice`/`!index@arr`/`!optionSymbol`, `optionTicker`, `optionOpenInterest` and the private
`GREEK_UPDATE`/`RISK_LEVEL_CHANGE` events. See
[`OPTIONS_WEBSOCKETS.md`](./OPTIONS_WEBSOCKETS.md). Kline history delegates to
`market_data_system` when the target config has `marketDataAddr`.

**References:** Binance Developer Docs, Derivatives Trading Options (accessed 2026-12-09); the
official `binance-sdk-derivatives-trading-options` OpenAPI 1.0.0 models; the official
`binance/binance-api-postman` Options collection; Binance's Options API FAQ.

> Binance is the compatibility reference, not the authority for our state. Contract terms, fills,
positions, margin and settlement remain in the options ledger. Public market data is served by the
market-data service; private account/trading data is served by the options BFF.

---

## 1. Compatibility contract

| Decision | V1 shape |
|---|---|
| Reference instrument | **QQQ/USD** ETF/fiat; 100 shares per contract; USD quote/settle (crypto/USDT uses the same model) |
| Public REST | `/eapi/v1/*` market-data subset served by `market_data_system`; `exchangeInfo`, `openInterest` and `exerciseHistory` served from the options read model |
| Private REST | `/eapi/v1/*` account/order/position/listenKey subset served by the options BFF |
| Public WebSocket | `/market/stream`, `/public/stream` (plus native `/ws` and `/stream`) |
| Private WebSocket | `/private/stream` with a `listenKey` |
| Auth | `X-MBX-APIKEY` plus HMAC-SHA256 `signature`, `timestamp`, `recvWindow`; RSA/Ed25519 optional |
| Wire format | Binance field names, casing, decimal strings and millisecond timestamps |
| Order types | `LIMIT` (GTC/IOC/FOK/GTX) as the compatibility core; `MARKET` is an additive extension |
| Margin/leverage | Optional `leverage`/`marginMode` order extensions and additive account/position fields; native `/options/v1/margin/*` and `/options/v1/risk` reads |
| Block trade / MMP / TradFi | Not V1; endpoints return a typed `-1020 UNSUPPORTED_OPERATION` |
| User management | API keys map to numeric users; KYC/withdrawals/sub-accounts remain postponed |
| Versioning | `/eapi/v1` is the compatibility surface; platform-native additions live under `/options/v1` or are additive fields |

The goal is **drop-in compatibility for the common options client**: public market data, account
and positions, LIMIT place/cancel/query, open/history orders, user trades and the user-data stream.
Clients must ignore unknown additive fields; strict clients that reject them should use the native
endpoints instead.

---

## 2. Service topology and routing

```text
client
  │
  ├─ REST  /eapi/v1/ping|time|depth|trades|klines|mark|ticker|index
  │          └──────────────► market-data service ──► engine / pricer / TDengine
  │
  ├─ REST  /eapi/v1/exchangeInfo|openInterest|exerciseHistory
  │          └──────────────► options BFF / read model ──► options ledger / control plane
  │
  ├─ REST  /eapi/v1/account|position|order|openOrders|...
  │          └──────────────► options BFF ──► options ledger ──► dispatcher ──► engine
  │
  ├─ WS    /market/stream, /public/stream
  │          └──────────────► market-data service
  │
  └─ WS    /private/stream (listenKey)
             └──────────────► options BFF ──► ledger/engine event projection
```

- The edge gateway terminates TLS and routes by path. Public market-data paths can go directly to
  the market-data service; private paths go to the BFF.
- The BFF is stateless for trading. It creates a durable `PlaceOptionIntent`/`CancelOptionIntent`
  and returns the Binance-shaped order; the existing outbox/dispatcher remains the sole engine
  writer. The implementation is `order_system/src/eapi.rs`; `order_system/src/options_api.rs`
  carries the native reads and market-data projections.
- The market-data service remains the fan-out tier. It derives Binance payloads from the engine feed
  and the pricer's mark/IV/Greeks view; it does not become the ledger.
- `exchangeInfo` is generated from the options ledger/control-plane contract read model. The BFF
  caches it with an `ETag`; market data uses the same contract metadata for stream names.

### 2.1 Symbol format

Binance option symbols are **uppercase**: `QQQ-261225-500-C` (underlying `QQQUSD`, expiry `YYMMDD`,
strike, `C`/`P`). Our internal contract id may be lowercase, e.g. `qqqusd-261225-500-c`; the API
layer keeps an explicit mapping:

```text
apiSymbol       = QQQ-261225-500-C   (symbol in every exchangeInfo document)
apiUnderlying   = QQQUSD
right           = CALL | PUT         (side in shared terms metadata)
strikePrice     = "500"
expiryDate      = 1798185600000  (ms)
unit            = 100            (shares per contract)
multiplier      = "100"
priceTick       = "0.01"  priceDecimals = 2
quantityStep    = "1"     quantityDecimals = 0   quoteDecimals = 2
targetId        = qqq-261225-500-c   (internal BFF target id; never the public symbol)
contractId      = 1                  (options-ledger contract id)
marketDataSymbol = qqq-261225-500-c  (the /md/ws feed/topic key)
```

The shared metadata names are the same across `/demo/api/backends`, `/demo/api/state`, all three
`exchangeInfo` documents, the native `/options/v1` responses and market-data `/info`: `symbol`,
`targetId`, `contractId`, `marketDataSymbol`, `priceDecimals`, `priceTick`, `quantityDecimals`,
`quantityStep`/`stepSize`, `quoteDecimals` and `tradingStatus`, with option terms
`underlying`/`underlyingCode`, `expiryDate`, `lastTradeTs`, `settlementTs`, `cutoffTime`,
`strikePrice`, `side` and `multiplier`. Binance `filters` retain `tickSize`/`stepSize`; native
`/options/v1/contract` also keeps `qtyStep`/`stepSize`, and `/eapi/v1/exchangeInfo` keeps
`priceScale`/`quantityScale`. `/demo/api/*` keeps the legacy snake_case precision aliases.
Market-data `/md/info` entries (service-internal; terminal discovery uses exchangeInfo) are keyed by their feed `symbol` (also `marketDataSymbol`) and publish
`apiSymbol`, `targetId`, `contractId` and precision/terms so a client can bind the exchange symbol
to the feed without guessing; `/md/info.symbol_id` is opaque and is **not** the contract id.

QQQ/USD is an ETF/fiat pair: base `QQQ`, quote/settle `USD`, and **100 shares per contract**. API
`quantity` is contracts; the ledger converts it to `quantity × unit` shares for the engine; `price`
is USD per share; premium cash is `price × unit × contracts`. `contractType`/`underlyingType` are
`ETF_OPTIONS`/`ETF` (opaque strings; Binance's crypto options currently use
`CRYPTO_OPTIONS`/`CRYPTO`).

The mapping is stored in the contract read model and reused by REST, WebSocket stream names and
user-data events. Public APIs use the Binance symbol; internal engine/symbol ids never leak into the
compatibility surface.

---

## 3. Authentication and authorization

### 3.1 Request signing

| Item | Value |
|---|---|
| API key header | `X-MBX-APIKEY: <key>` |
| Signature | HMAC-SHA256 over the exact query string (and body where applicable), hex-encoded |
| Timestamp | `timestamp=<ms>`; must be inside `recvWindow` |
| Receive window | `recvWindow`, default 5000 ms, max 60000 ms |
| Signature field | `signature=<hex>` |
| Optional keys | RSA/Ed25519 signatures; HMAC is the V1 default |

- Public market-data endpoints require no key.
- `USER_DATA`, `TRADE` and `USER_STREAM` endpoints require a valid key and signature.
- A key maps to `{user_id, permissions, margin_tier, rate_limit_profile}`. The API never accepts a
  raw `userId` query parameter; that remains a demo-only BFF detail.
- The options BFF verifies the key/signature locally with a key cache from the control plane, or
  calls a key-introspection endpoint. The ledger sees only the authenticated numeric user.
- The user-facing auth/KYC work is postponed, but the wire contract is ready: a demo key can be
  issued by the control plane, and the same code path later uses real accounts.
- Internal calls from the BFF to the options ledger/dispatcher use service mTLS; the public edge
  never reaches the ledger directly.

### 3.2 Security types

| Type | Endpoints |
|---|---|
| `MARKET_DATA` | ping, time, exchangeInfo, depth, trades, klines, mark, ticker, index, openInterest, exerciseHistory |
| `USER_DATA` | marginAccount, bill, position, openOrders, userTrades, commission, exerciseRecord |
| `TRADE` | order place/cancel/query/history, batch orders, allOpenOrders, allOpenOrdersByUnderlying |
| `USER_STREAM` | listenKey create/keepalive/close |

### 3.3 Errors

Every error is the shared BFF envelope with a Binance numeric `code`, human `msg`, BFF `kind`,
`retryable`, `retryAfterMs` and `data` (#63i); `429` and `503` responses also carry
`Retry-After: 1`:

```json
{"code": -1121, "msg": "Invalid symbol.", "kind": "invalid_symbol", "retryable": false, "retryAfterMs": null, "data": null}
```

Additive `reason` is used for machine-readable margin/risk rejects:

```json
{"code": -2010, "msg": "Order rejected: margin risk checkpoint is stale.", "kind": "options_stale_risk", "retryable": false, "retryAfterMs": null, "data": null, "reason": "risk_stale"}
```

Ambiguous timeouts use `504` / `-1007` / `kind: "timeout"` / `retryable: true` and never report
`REJECTED`. Native `/demo/api/*` and `/options/v1/*` expose the shared envelope at the top level
and keep the legacy `error: {kind,message,leader_id,leader_addr,code,msg,retryable,retryAfterMs,data}`
compatibility object.

| Code | Meaning | HTTP |
|---:|---|---:|
| `-1000` | Unknown error | 500 |
| `-1001` | Service unavailable / dependency timeout | 503 |
| `-1002` | Unauthorized | 401 |
| `-1003` | Too many requests | 429 |
| `-1006` | Unexpected response | 503 |
| `-1007` | Timeout | 504 |
| `-1013` | Invalid message/filter failure | 400 |
| `-1015` | Too many orders | 429 |
| `-1020` | Unsupported operation | 400 |
| `-1021` | Invalid timestamp | 400 |
| `-1022` | Invalid signature | 401 |
| `-1100` | Illegal characters | 400 |
| `-1102` | Mandatory parameter empty/malformed | 400 |
| `-1103` | Unknown parameter | 400 |
| `-1115` | Invalid timeInForce | 400 |
| `-1116` | Invalid order type | 400 |
| `-1117` | Invalid side | 400 |
| `-1120` | Invalid interval | 400 |
| `-1121` | Invalid/retired symbol | 400 |
| `-1125` | Invalid listen key | 400 |
| `-1127` | Time range too large | 400 |
| `-1128` | Invalid underlying/contract | 400 |
| `-1130` | Invalid parameter | 400 |
| `-1131` | recvWindow too large | 400 |
| `-2010` | New order rejected (`reason` details) | 400 |
| `-2011` | Cancel rejected | 400 |
| `-2013` | No such order | 400 |
| `-2014` | Bad API key format | 401 |
| `-2015` | Rejected API key | 401 |
| `-2018` | Insufficient balance (long premium) | 400 |
| `-6073` | Search window restricted | 400 |

Extension reasons on `-2010`: `risk_stale`, `insufficient_margin`, `leverage_exceeds_cap`,
`close_only`, `position_limit`, `open_interest_limit`, `price_band`, `contract_not_trading`.
A contract that is not trading (draft/listed/expiry-halted), a close-only/settling/expired
contract, or a placement after the last-trade cutoff is rejected with `-2010`
(`reason: "contract_not_trading"` or the applicable margin reason); cancels and reduce-only
orders still follow the replicated ledger gate.

---

## 4. Common conventions

| Environment | REST | WebSocket |
|---|---|---|
| Production reference | `https://eapi.binance.com` | `wss://fstream.binance.com` (current SDK `/market`, `/public`, `/private`) |
| Legacy alias | — | `wss://nbstream.binance.com/eoptions` (gateway alias) |
| Test/demo | configurable host + `/eapi/v1` | configurable host + the same stream paths |

- JSON object/array; `Content-Type: application/json`.
- All timestamps are Unix milliseconds.
- Prices, quantities, margins and Greeks are **decimal strings**; never `f64` on the wire. Fees
  follow Binance's endpoint shape: the order response `fee` is an integer, while `userTrades` and
  `commission` use exact decimal strings.
- `priceScale` and `quantityScale` tell clients how to display prices/quantities; the additive
  `priceDecimals`/`quantityDecimals`/`priceTick`/`quantityStep`/`stepSize`/`quoteDecimals`/
  `multiplier` fields match the other discovery surfaces, `targetId` is the internal BFF target
  id, and `marketDataSymbol` is the `/md/ws` feed key (`contractId` is the ledger contract id).
- `status` is the raw replicated contract status (`PENDING`/`TRADING`/`CLOSE_ONLY`/`EXPIRY_HALT`/
  `SETTLING`/`SETTLED`/`DELISTED`); the additive `tradingStatus` is the explicit canonical
  lifecycle (`TRADING`/`CLOSE_ONLY`/`SETTLING`/`EXPIRED`/`HALTED`) combining ledger status, the
  LiveContract phase and the expiry/cutoff window. The same contract-status resolution feeds
  `/api/v1/backends`, `/eapi/v1/exchangeInfo`, `/options/v1/contract` and `/options/v1/chain`
  (whose rows also carry the raw ledger `status`), so a `PENDING`/listed contract is `HALTED`
  everywhere. Native `/options/v1/margin/quote` and order entry reject a non-trading contract
  with `400 options_contract_not_trading` before quoting or creating an intent; reduce-only
  paths remain only while the ledger accepts reduction. `expiryDate`/`lastTradeTs`/`settlementTs`
  and `cutoffTime` (close-only cutoff = `lastTradeTs - cutoffMs`) are explicit millisecond
  timestamps.
- Order `quantity` is contracts; `price` is premium in the quote asset per contract; `unit` is the
  base quantity represented by one contract.
- Pagination: `startTime`, `endTime`, `limit`, `fromId`, `orderId`; default/max limits follow
  Binance; oversized windows fail with `-1127`/`-6073`.
- `recvWindow` is at most 60,000 ms; `timestamp` must be inside it.
- Public rate limits are in `exchangeInfo.rateLimits`; the current Options profile is
  `REQUEST_WEIGHT` 2,400/minute. Weight is returned in `X-MBX-USED-WEIGHT-1M`; order counts in
  `X-MBX-ORDER-COUNT-1M`.
- `429` includes `Retry-After`; repeated abuse may return `418`/IP ban.
- `503` with an unknown execution result is **not** a failed order; clients must query
  `/eapi/v1/order` or rely on the user stream before retrying.
- Idempotency: `newClientOrderId`/`clientOrderId` is the retry key. A duplicate pending key returns
  the existing order; a key reused for a different intent is rejected.

---

## 5. Public REST API

### 5.1 Endpoint map

| Binance endpoint | Served by | V1 | Notes |
|---|---|---|---|
| `GET /eapi/v1/ping` | market-data | yes | `{}`; no auth |
| `GET /eapi/v1/time` | market-data/BFF | yes | `{serverTime}` |
| `GET /eapi/v1/exchangeInfo` | BFF/options read model | yes | contracts, assets, symbols, filters, margins, rate limits |
| `GET /eapi/v1/depth` | market-data | yes | `limit` 10/20/50/100/500/1000 |
| `GET /eapi/v1/trades` | market-data | yes | recent trades; `limit` capped |
| `GET /eapi/v1/historicalTrades` | BFF (engine event window) | yes | `fromId`/`limit`, oldest-first fills (retained window only) |
| `GET /eapi/v1/klines` | market-data/TDengine | yes | Binance kline arrays; intervals below |
| `GET /eapi/v1/mark` | market-data/pricer | yes | mark, bid/ask/mark IV, Greeks, limits |
| `GET /eapi/v1/ticker` | market-data | yes | 24 h rolling ticker |
| `GET /eapi/v1/index` | market-data/pricer | yes | underlying index price |
| `GET /eapi/v1/openInterest` | options ledger/pricer read model | yes | underlying + expiration |
| `GET /eapi/v1/exerciseHistory` | options ledger/Postgres | yes | public historical exercises |
| `GET /eapi/v1/blockTrades` | — | later | block/RFQ phase; `-1020` |

### 5.2 `GET /eapi/v1/exchangeInfo`

```json
{
  "timezone": "UTC",
  "serverTime": 1765296000000,
  "optionContracts": [
    {"baseAsset": "QQQ", "quoteAsset": "USD", "underlying": "QQQUSD", "settleAsset": "USD"}
  ],
  "optionAssets": [{"name": "USD"}],
  "optionSymbols": [
    {
      "symbol": "QQQ-261225-500-C",
      "side": "CALL",
      "strikePrice": "500",
      "underlying": "QQQUSD",
      "unit": 100,
      "liquidationFeeRate": "0.0019",
      "minQty": "1",
      "maxQty": "1000",
      "initialMargin": "0.20",
      "maintenanceMargin": "0.16",
      "minInitialMargin": "0.10",
      "minMaintenanceMargin": "0.08",
      "priceScale": 2,
      "quantityScale": 0,
      "priceDecimals": 2,
      "priceTick": "0.01",
      "quantityDecimals": 0,
      "quantityStep": "1",
      "stepSize": "1",
      "quoteDecimals": 2,
      "multiplier": "100",
      "expiryDate": 1798185600000,
      "lastTradeTs": 1798070400000,
      "settlementTs": 1798243200000,
      "cutoffTime": 1797771900000,
      "quoteAsset": "USD",
      "contractType": "ETF_OPTIONS",
      "underlyingType": "ETF",
      "nakedSell": true,
      "status": "TRADING",
      "tradingStatus": "TRADING",
      "targetId": "qqq-261225-500-c",
      "marketDataSymbol": "qqq-261225-500-c",
      "contractId": 1,
      "filters": [
        {"filterType": "PRICE_FILTER", "minPrice": "0.01", "maxPrice": "10000", "tickSize": "0.01", "minQty": "1", "maxQty": "1000", "stepSize": "1"}
      ]
    }
  ],
  "rateLimits": [
    {"rateLimitType": "REQUEST_WEIGHT", "interval": "MINUTE", "intervalNum": 1, "limit": 2400}
  ]
}
```

- `initialMargin`/`maintenanceMargin` are **policy floors or current representative ratios**, not
  the final stress requirement. The authoritative requirement is the margin quote and
  `/marginAccount`; this is a deliberate deviation because our margin is scenario-based. Clients
  that need exact size must use `/options/v1/margin/quote` or the additive account fields.
- `status`: `PENDING`, `TRADING`, `CLOSE_ONLY`, `EXPIRY_HALT`, `SETTLING`, `SETTLED`, `DELISTED`;
  `tradingStatus` collapses this with the LiveContract phase and cutoffs into
  `TRADING`/`CLOSE_ONLY`/`SETTLING`/`EXPIRED`/`HALTED`.
- `nakedSell` reflects whether margin writing is enabled for the contract; cash-secured puts may
  still be allowed.
- `filters` follow the Binance `PRICE_FILTER` shape; tick/lot are enforced before the ledger
  intent.

### 5.3 Depth, trades and klines

`GET /eapi/v1/depth?symbol=QQQ-261225-500-C&limit=100`

```json
{
  "bids": [["10.00", "10"]],
  "asks": [["10.10", "20"]],
  "T": 1765296000123,
  "lastUpdateId": 361
}
```

`GET /eapi/v1/trades` returns an array:

```json
[{"id": 2323857420768529000, "tradeId": 1, "symbol": "QQQ-261225-500-C",
  "price": "10.00", "qty": "1", "quoteQty": "1000", "side": -1, "time": 1765296000123}]
```

`side` is `1` for buy, `-1` for sell. `tradeId` is the deterministic public trade id derived from
`(market_seq, sub_seq)`; it is stable across replicas and replay.

`GET /eapi/v1/historicalTrades?symbol=...&fromId=...&limit=...` returns fills from the retained
engine event window at or after `fromId` in oldest-first order (same row shape as `/trades`);
`limit` defaults to 100 and is capped at 1,000. It is the REST snapshot/backfill fallback for the
public/private options streams.

`GET /eapi/v1/klines?symbol=...&interval=1m&startTime=...&endTime=...&limit=...` returns Binance
arrays:

```json
[[1765296000000, "10.0", "10.2", "9.8", "10.1", "5",
  1765296059999, "5050.0", 12, "2", "2020.0", "0"]]
```

Supported intervals: `1m`, `3m`, `5m`, `15m`, `30m`, `1h`, `2h`, `4h`, `6h`, `8h`, `12h`, `1d`,
`3d`, `1w`, `1M`; `1s` remains a native extension. Bars are trade-derived and gap-aware; the
market-data history design applies.

### 5.4 Mark, ticker, index, open interest, exercises

`GET /eapi/v1/mark` (array):

```json
[{"symbol": "QQQ-261225-500-C", "markPrice": "10.00",
  "bidIV": "0.24", "askIV": "0.26", "markIV": "0.25",
  "delta": "0.50", "theta": "-0.05", "gamma": "0.01", "vega": "0.10",
  "highPriceLimit": "12.00", "lowPriceLimit": "8.00", "riskFreeInterest": "0.04"}]
```

`GET /eapi/v1/ticker` (array; a single-element array when `symbol` is supplied):

```json
[{"symbol": "QQQ-261225-500-C", "priceChange": "-0.20", "priceChangePercent": "-0.0196",
  "lastPrice": "10.00", "lastQty": "1", "open": "10.20", "high": "10.30", "low": "9.80",
  "volume": "5", "amount": "5000", "bidPrice": "9.95", "askPrice": "10.05",
  "openTime": 1765209600000, "closeTime": 1765296000000, "firstTradeId": 1, "tradeCount": 5,
  "strikePrice": "500", "exercisePrice": "500.00"}]
```

`GET /eapi/v1/index?underlying=QQQUSD` → `{"time": 1765296000000, "indexPrice": "500.00"}`.

`GET /eapi/v1/openInterest?underlyingAsset=QQQ&expiration=261225` → array:

```json
[{"symbol": "QQQ-261225-500-C", "sumOpenInterest": "401",
  "sumOpenInterestUsd": "20050000.00", "timestamp": "1765296000000"}]
```

`GET /eapi/v1/exerciseHistory` → array:

```json
[{"symbol": "QQQ-250121-400-P", "strikePrice": "400",
  "realStrikePrice": "388.44", "expiryDate": 1737417600000,
  "strikeResult": "REALISTIC_VALUE_STRICKEN"}]
```

`strikeResult`: `REALISTIC_VALUE_STRICKEN` (exercised) or `EXTRINSIC_VALUE_EXPIRED` (expired OTM).

### 5.5 Rate weights

| Endpoint | Weight |
|---|---:|
| ping, time, exchangeInfo, klines, index | 1 |
| depth | 1 (5/10/20/50), 5 (100), 10 (500), 20 (1000) |
| mark | 5 |
| trades | 5 |
| ticker | 1 single; 40 all |
| openInterest | 0 |
| exerciseHistory | 3 |

---

## 6. Private REST API

### 6.1 Endpoint map

| Binance endpoint | Method | V1 | Internal path |
|---|---|---|---|
| `/eapi/v1/marginAccount` | GET | yes | options ledger account/margin |
| `/eapi/v1/account` | GET | alias | legacy alias for `marginAccount` |
| `/eapi/v1/bill` | GET | yes | funding flow |
| `/eapi/v1/position` | GET | yes | positions |
| `/eapi/v1/order` | POST | yes | `PlaceOptionIntent` + outbox |
| `/eapi/v1/order` | DELETE | yes | `CancelOptionIntent` |
| `/eapi/v1/order` | GET | yes | intent/order projection |
| `/eapi/v1/openOrders` | GET | yes | open intents/orders |
| `/eapi/v1/historyOrders` | GET | yes | ledger order history (all lifecycle states in the retention window) |
| `/eapi/v1/userTrades` | GET | yes | replicated fill records (keyed by `(log_index, ordinal)`), with realized PnL/fees |
| `/eapi/v1/batchOrders` | POST | yes | up to 100 intents |
| `/eapi/v1/batchOrders` | DELETE | yes | batch cancel (up to 100) |
| `/eapi/v1/allOpenOrders` | DELETE | yes | cancel by symbol; `{cancelled,pending,errors}` per-order outcomes |
| `/eapi/v1/allOpenOrdersByUnderlying` | DELETE | yes | cancel by underlying; `{cancelled,pending,errors}` per-order outcomes |
| `/eapi/v1/commission` | GET | yes | fee schedule |
| `/eapi/v1/exerciseRecord` | GET | yes | user exercises |
| `/eapi/v1/listenKey` | POST/PUT/DELETE | yes | user stream session |
| `/eapi/v1/transfer` | POST | no | collateral transfer is `/demo/api/wallet/transfer` only |
| `/eapi/v1/stock/contract` | POST | later | TradFi only; `-1020` |
| `/eapi/v1/mmp*`, `/countdownCancelAll*` | — | later | MM protection; `-1020` |
| `/eapi/v1/block/*`, `/blockTrades` | — | later | block/RFQ phase; `-1020` |

### 6.2 Margin account

`GET /eapi/v1/marginAccount`

```json
{
  "asset": [{
    "asset": "USD",
    "marginBalance": "100000.00",
    "equity": "99995.00",
    "available": "90000.00",
    "initialMargin": "10000.00",
    "maintMargin": "6911.00",
    "unrealizedPNL": "-5.00",
    "adjustedEquity": "100000.00"
  }],
  "greek": [{"underlying": "QQQUSD", "delta": "0.50", "gamma": "0.01", "theta": "-0.05", "vega": "0.10"}],
  "time": 1765296000000,
  "canTrade": true,
  "canDeposit": true,
  "canWithdraw": false,
  "reduceOnly": false,
  "tradeGroupId": -1
}
```

Additive extension fields (safe for clients that ignore unknown keys):

```json
{"marginMode": "MARGIN", "leverage": "5.00", "health": "1.45", "freeMargin": "0.00"}
```

- `initialMargin`/`maintMargin` are the current total `IM`/`MM` across margin-mode shorts.
- `equity` is the Binance account equity; our `margin_equity` (cash minus short liability) is
  exposed as `health`/`freeMargin` in the extension. Long option value is excluded from margin in
  V1.
- `reduceOnly` becomes true when the account is close-only.

### 6.3 Position

`GET /eapi/v1/position?symbol=...`

```json
[{
  "entryPrice": "10.00",
  "symbol": "QQQ-261225-500-C",
  "side": "SHORT",
  "quantity": "-1",
  "markValue": "-1000.00",
  "unrealizedPNL": "0.00",
  "markPrice": "10.00",
  "strikePrice": "500",
  "expiryDate": 1798185600000,
  "priceScale": 2,
  "quantityScale": 0,
  "optionSide": "CALL",
  "quoteAsset": "USD",
  "time": 1765296000000,
  "bidQuantity": "10",
  "askQuantity": "20",
  "leverage": "5.00",
  "initialMargin": "10000.00",
  "maintenanceMargin": "6911.00",
  "health": "1.45",
  "liquidationPrice": "620.00"
}]
```

Additive extension fields: `marginMode`, `leverage`, `initialMargin`, `maintenanceMargin`,
`health`, `liquidationPrice` (indicative; null for multi-position accounts).

### 6.4 New order

`POST /eapi/v1/order` (signed, form/query or JSON body):

| Parameter | Required | Notes |
|---|---|---|
| `symbol` | yes | Binance option symbol |
| `side` | yes | `BUY` or `SELL` |
| `type` | yes | `LIMIT`; `MARKET` is an extension |
| `quantity` | yes | contracts (integer for QQQ/USD), decimal string |
| `price` | LIMIT | premium per share in the quote asset (USD) |
| `timeInForce` | LIMIT | `GTC`, `IOC`, `FOK`, `GTX` |
| `reduceOnly` | no | close/reduce only |
| `postOnly` | no | equivalent to GTX |
| `newOrderRespType` | no | `ACK`, `RESULT` or `FULL` (default `ACK`) |
| `waitMs` | no | Optional bounded wait for `RESULT`/`FULL`/cancel (`0..=2000`; default 0 for `ACK`, 1000 ms for `RESULT`/`FULL`) |
| `newClientOrderId` | no | retry key; `clientOrderId` alias |
| `isMmp` | no | later (MMP); `-1020` |
| `selfTradePreventionMode` | no | `NONE`, `EXPIRE_TAKER`, `EXPIRE_MAKER`, `EXPIRE_BOTH` |
| `leverage` | no | **extension**; 1..policy cap |
| `marginMode` | no | **extension**; `CASH_SECURED` or `MARGIN` |
| `expectedRiskEpoch` | no | **extension**; quoted risk epoch; a short accepts it within 5 checkpoint epochs of the current epoch (`risk_stale` otherwise) |

```json
{
  "orderId": 4611875134427365000,
  "symbol": "QQQ-261225-500-C",
  "price": "10.00",
  "quantity": "1",
  "executedQty": "0",
  "fee": 0,
  "side": "SELL",
  "type": "LIMIT",
  "timeInForce": "GTC",
  "reduceOnly": false,
  "postOnly": false,
  "createTime": 1765296000123,
  "updateTime": 1765296000123,
  "status": "NEW",
  "avgPrice": "0",
  "source": "API",
  "clientOrderId": "mm-quote-1",
  "priceScale": 2,
  "quantityScale": 0,
  "optionSide": "CALL",
  "quoteAsset": "USD",
  "mmp": false,
  "selfTradePreventionMode": "NONE",
  "leverage": "5.00",
  "marginMode": "MARGIN"
}
```

Order flow:

1. Verify key/signature, contract status, precision, `reduceOnly`, STP and margin.
2. For `SELL`, call `QuoteOptionMargin` with the requested leverage/margin mode; the ledger
   recomputes the quote at apply and accepts an `expectedRiskEpoch` within 5 epochs of the current
   checkpoint; reject with `-2010` + `reason` if stale/insufficient/over cap.
3. Write `PlaceOptionIntent` + outbox; return HTTP `200` with the Binance-shaped order,
   `orderId` = ledger intent/order id, `status = NEW`/`ACCEPTED`.
4. `ACK` returns after the intent is durable (`PENDING_NEW` until bound). `RESULT`/`FULL` wait for
   the dispatcher bind and first engine response up to `waitMs` (default 1000 ms, capped at 2 s);
   if still unresolved after the wait the response is `202` with the explicit pending status.
   `FULL` includes `fills` rows from engine events (`tradeId`, `price`, `qty`, `commission`,
   `commissionAsset`, `maker`). The native `202` intent-status URL and `intentId` are additive
   headers/fields for clients that want the internal handoff.
5. `cancel` writes `CancelOptionIntent`; `DELETE` waits up to `waitMs` (default 1000 ms, capped at
   2 s), returns `200` with the terminal projection, `202` with `PENDING_CANCEL` while unresolved,
   or `409` if the engine rejected the cancel (the order stays open and `cancel_pending` is
   cleared). `DELETE` is idempotent.
6. Native `/options/v1/orders/{id}` amend waits up to `wait_ms` (cap 2 s): `200` with `NEW` when
   the new terms are confirmed, `202` with `PENDING_AMEND` while unresolved, or `409` when the
   engine rejects the amend and the previous terms remain.
7. `clientOrderId` duplicates return the existing order; a different intent with the same key is
   rejected.
8. Lifecycle statuses are explicit: `PENDING_NEW`, `NEW`, `PARTIALLY_FILLED`, `FILLED`,
   `PENDING_CANCEL`, `PENDING_AMEND`, `CANCELED`, `REJECTED`, `EXPIRED`. Timeouts never report
   `REJECTED`.

**Deviations:** Binance's current enum is LIMIT-only; `MARKET` is our extension and is implemented
as an IOC-style order at the price band edge. `leverage`/`marginMode` are extensions. Our lifecycle
uses `PENDING_NEW` for a durable unbound intent and `NEW` for a bound open order (no separate
`ACCEPTED` state); clients treat both as open/pending. The `RESULT`/`FULL` wait is bounded at 2 s
instead of unbounded and an unresolved wait returns `202` with the explicit pending status.

### 6.5 Cancel and query

`DELETE /eapi/v1/order?symbol=...&orderId=...|origClientOrderId=...`

- `orderId` or `origClientOrderId` (also `clientOrderId`) required.
- Cancel is idempotent: canceling a terminal order returns its terminal projection or `-2011`
  when the order never existed.
- `DELETE /eapi/v1/allOpenOrders?symbol=...`
- `DELETE /eapi/v1/allOpenOrdersByUnderlying?underlying=...[&group=...&side=...&expiryTs=...]`
- `DELETE /eapi/v1/batchOrders?symbol=...&orderIds=[...]&clientOrderIds=[...]` (max 100)
- `GET /eapi/v1/order?symbol=...&orderId=...|origClientOrderId=...`
- `GET /eapi/v1/openOrders` (optional symbol; status `NEW`/`ACCEPTED`/`PARTIALLY_FILLED`)
- `GET /eapi/v1/historyOrders` (all user orders on the symbol within the retention window,
  including open/partially-filled lifecycle states; supports `orderId`, `startTime`, `endTime`
  and `limit` filters)
- `GET /eapi/v1/userTrades` (replicated fill-level records per user/contract: each engine fill
  is stored once per side with `tradeId`/`orderId`/`intentId`/`clientOrderId`, price/quantity,
  quote notional, signed `fee` + `feeAsset`, `liquidity` (`MAKER`/`TAKER`), `realizedProfit`
  and replicated fill `time`; supports `orderId`, `fromId` (inclusive trade id floor),
  `startTime`, `endTime` and `limit`)
- `GET /eapi/v1/commission` (`underlying`, `makerFee`, `takerFee`)
- `GET /eapi/v1/exerciseRecord` (one row per replicated `OptionSettlement` across all
  contracts on the ledger, with the expiry settlement's real timestamp/seq; supports the filters
  above and cursor pagination)
- `GET /eapi/v1/bill` (`id`, `recordId`, `asset`, signed `amount`, `symbol`, `type`, `direction`,
  `createDate`, `updateDate`, `state`, `reason`, `seq`; the BFF reads the ledger-wide transfer
  table once per user and dedupes by transfer id rather than copying rows per contract target)

`POST /eapi/v1/batchOrders` accepts at most **100** orders. Binance processes them concurrently and
does not guarantee response order; our BFF preserves request order and returns one result per
order, which is a strict superset for clients that only read the array. The BFF builds every valid
command first and groups them by options ledger, so a batch crossing several contracts on one
ledger reserves every valid intent in one `SubmitBatch` Raft entry while malformed rows get
per-item errors. `DELETE /eapi/v1/batchOrders` and the scoped mass-cancel routes (`allOpenOrders`,
`allOpenOrdersByUnderlying`, native `DELETE /options/v1/orders`, `POST /options/v1/orders/cancel-all`)
also batch their cancel intents through `SubmitBatch` and return `{cancelled,pending,errors}`
arrays of `{code,msg,orderId,intentId,clientOrderId,status,engineSequence}` outcomes; mass cancel
cursor-pages all matching open orders, so more than 128 open orders are fully processed without
touching another symbol or underlying. `POST /options/v1/orders/cancel/batch` is the explicit
id-list server-side batch cancel: it groups orders across contracts on one options ledger, sends
one ledger `SubmitBatch` and one dispatcher engine batch per target, and with a positive `wait_ms`
waits on one `WaitOrders` watch for terminal or cancel-dead outcomes, returning per-item
`BatchOrderResult` rows in request order (unknown/foreign/symbol-mismatched rows stay item-local).
Batch amend is not provided; use batch cancel + batch placement to replace a ladder (single-order
amend remains available).

Query parameters for the read endpoints:

| Endpoint | Parameters |
|---|---|
| `openOrders` | `symbol?`, `orderId?`, `startTime?`, `endTime?`, `recvWindow?` (cursor-walks all matching open orders across contracts; no 128-row truncation) |
| `historyOrders` | `symbol` (required), `orderId?`, `fromId?` (created-seq floor), `startTime?`, `endTime?`, `limit?` (1..=512), `cursor?`/`before?` (exclusive created-seq), `recvWindow?`; returns `X-Next-Cursor`/`X-Has-More` |
| `userTrades` | `symbol` (required), `orderId?`, `fromId?` (inclusive trade-id floor), `startTime?`, `endTime?`, `limit?` (1..=1000), `cursor?`/`before?` (exclusive trade-id ceiling), `recvWindow?`; returns `X-Next-Cursor`/`X-Has-More` |
| `order` GET | `symbol`, `orderId?` or `origClientOrderId?`, `recvWindow?` |
| `batchOrders` DELETE | `symbol`, `orderIds?`, `clientOrderIds?`, `recvWindow?` |
| `allOpenOrders` | `symbol`, `recvWindow?` |
| `allOpenOrdersByUnderlying` | `underlying`, `recvWindow?` |
| `commission` | `recvWindow?` |
| `exerciseRecord` | `symbol?`, `startTime?`, `endTime?`, `fromId?` (settlement seq floor), `cursor?`/`before?` (exclusive seq), `recordId?`, `limit?` (1..=1000), `recvWindow?`; returns `X-Next-Cursor`/`X-Has-More` |
| `bill` | `currency`/`asset` (e.g. `USD`), `recordId?`, `fromId?` (transfer-id floor), `startTime?`, `endTime?`, `limit?` (1..=1000), opaque `cursor?`/`before?`, `recvWindow?`; returns `X-Next-Cursor`/`X-Has-More` |
| `position` | `symbol?`, `recvWindow?` |
| `marginAccount` | `recvWindow?` |

Field subsets returned by the read endpoints:

| Endpoint | Fields |
|---|---|
| `userTrades` | `id, tradeId, orderId, intentId, clientOrderId, symbol, price, quantity, quoteQty, fee, feeAsset, realizedProfit, side, type, liquidity, time, priceScale, quantityScale, optionSide, quoteAsset` |
| `commission` | `commissions:[{underlying, makerFee, takerFee}]` |
| `exerciseRecord` | `id, recordId, currency, symbol, exercisePrice, quantity, amount, fee, shortfall, createDate, settlementTs, seq, priceScale, quantityScale, optionSide, positionSide, quoteAsset` |
| `bill` | `id, recordId, asset, currency, amount, symbol, type, direction, createDate, updateDate, state, reason, seq` |

`fee` is negative for a charge and positive for a rebate. `liquidity` is `MAKER` or `TAKER`.
`realizedProfit` is the closing PnL for the fill, if any.

### 6.6 Listen key

`POST /eapi/v1/listenKey` → `{"listenKey":"..."}`
`PUT /eapi/v1/listenKey` (keepalive, same key, extends 60 minutes)
`DELETE /eapi/v1/listenKey`
`POST /options/v1/private/listen-key` `{"userId":7}` → `{"listenKey":"..."}` (native terminal route)
`PUT /options/v1/private/listen-key?userId=7` (keepalive)
`DELETE /options/v1/private/listen-key?listenKey=...` (or `?userId=...`)

Spot and perp expose the same shared key lifecycle on `POST/PUT/DELETE /api/v3/userDataStream`
and `POST/PUT/DELETE /fapi/v1/listenKey` (`userId`/`listenKey` query, form or JSON parameter).

- `POST` returns `{"listenKey":"..."}`; `PUT`/`DELETE` return `{}` (the native keepalive echoes
  the key).
- The key is valid for 60 minutes after creation/keepalive.
- The private WS URL is `/private/stream` with `?listenKey=...` (and the native
  `/ws/<listenKey>` alias), or `/demo/api/private/stream`; the target/product alias selects the
  options or desk protocol. A shared key validates on every product's socket.
- Expiry/delete sends `{"e":"listenKeyExpired","E":...,"u":<user>,"reason":...}` and closes the
  socket; the same revocation hook closes matching desk sockets.
- Keys live in the shared `ListenKeyStore`: a NATS JetStream KV bucket when `--nats-url` is set
  (any BFF replica validates and cross-replica deletes publish a revocation notification), with a
  process-local fallback for a single-replica lab. Trading state remains on the ledger.

---

## 7. WebSocket market streams

### 7.1 Connection and subscription

| Item | Value |
|---|---|
| Base (current SDK) | `wss://fstream.binance.com` with `/market`, `/public`, `/private` paths |
| Stream paths | `/market/stream`, `/public/stream`, `/private/stream` |
| Native aliases | `/ws` and `/stream` (existing market-data hub) |
| Legacy alias | `/eoptions` accepted by the gateway if clients still use the old base |
| Subscribe | `{"method":"SUBSCRIBE","params":["qqqusd@optionMarkPrice"],"id":1}` |
| Unsubscribe | `{"method":"UNSUBSCRIBE","params":[...],"id":2}` |
| List | `{"method":"LIST_SUBSCRIPTIONS","id":3}` |
| Limits | 1,024 streams/connection, 5 control messages/s, 24 h connection lifetime |
| Keepalive | server ping every 3 min; pong within 10 min; client ping gets pong |
| Payload cap | 1 MiB in/out; oversized closes `1009` |
| Combined streams | `/<path>/stream?streams=a/b`; payloads wrapped as `{"stream":"...","data":{...}}` |
| Slow consumer | queue overflow closes `1013`; client reconnects and re-snapshots |

The existing market-data hub already implements the subscription protocol, combined streams,
conflation, queue budgets and close codes; the options API adds the Binance stream names and
payloads.

### 7.2 Market streams (`/market/stream`)

| Binance stream | Update | Our source | Payload |
|---|---|---|---|
| `!index@arr` | 1 s | pricer/index | array of index events |
| `<symbol>@kline_<interval>` | 1 s | engine bars / TDengine | kline event |
| `!optionSymbol` | phase change | discovery registration phase | symbol phase event |
| `<symbol>@optionTicker` | per trade/BBO | engine rolling 24 h state | ticker event |
| `<underlying>@optionOpenInterest@<expirationDate>` | 60 s | BFF `/eapi/v1/openInterest` poll | open interest (cached latest batch replays on subscribe) |
| `<underlying>@optionMarkPrice` | 1 s | pricer mark view | mark/IV/Greeks (one frame per contract; legacy fan-out) |
| `<underlying>@optionMarkPrice@batch` | 1 s | pricer mark view | additive batched frame carrying every contract mark; preferred by the terminal when advertised |

Current `optionMarkPrice` payload:

```json
{"e":"optionMarkPrice","E":1762867543321,"s":"qqq-261225-500-c","contract":1,
 "mp":"10.00","mark":"10.00","last":"10.00","volume":"5","i":"500.00","u":"QQQ",
 "iv":"0.24","bidIv":"0.23","askIv":"0.26",
 "delta":"0.50","gamma":"0.01","vega":"0.10","theta":"-0.05","rho":"0.02",
 "bo":"9.90","ao":"10.10","bq":"10","aq":"20",
 "im":"4000.00","mm":"3000.00","epoch":42,"h":true}
```

The additive `optionMarkPrice@batch` frame moves the shared `E`/`i`/`u`/`epoch`/`h`/`reason`
fields to the envelope and puts the per-contract fields in `marks: [...]`, reducing a 500-strike
chain from ~500 frames/s to one frame per tick.

> **Compatibility gap:** Binance's SDK uses short fields in this stream (`e:"markPrice"`,
> `b`/`a` for bid/ask IV, `d`/`t`/`g`/`v` for delta/theta/gamma/vega, and `hl`/`ll`/`vo`/`rf`/`P`
> for price limits, volatility and estimated settlement). The current wire emits the long field
> names above; an alias layer is not implemented yet. See the compatibility matrix below.

`!optionSymbol` is emitted from the registration's additive, time-derived `phase` (and again on
every 30 s refresh). Payload:

```json
{"e":"optionSymbol","E":1765296000000,"s":"qqq-261225-500-c","ps":"TRADING","t":1765296000000}
```

`optionOpenInterest` payload:

```json
{"e":"openInterest","E":1765296000000,"s":"QQQ-261225-500-C","o":"401","h":"20050000.00"}
```

### 7.3 Public streams (`/public/stream`)

| Binance stream | Update | Our source | Payload |
|---|---|---|---|
| `<symbol>@optionTrade` | real-time | engine TRADE | trade event |
| `<symbol>@depth@<speed>` | 100/500 ms | engine depth | diff depth |
| `<symbol>@depth<levels>@<speed>` | 100/500 ms | engine depth | partial depth |
| `<symbol>@bookTicker` | real-time | engine BBO | best bid/ask |
| `<symbol>@optionTicker<expirationDate>` | 1 s | engine 24 h stats | ticker |

`<speed>` is `100ms` or `500ms`; `<levels>` is `5`, `10` or `20`. The current Binance SDK renders the ticker stream as `<symbol>@optionTicker<expirationDate>` with
no separator. Our gateway also accepts `<symbol>@optionTicker@<expirationDate>` and a missing
expiration (all expiries), so clients can use either spelling.

`optionTrade`:

```json
{"e":"trade","E":1762856064204,"T":1762856064203,"s":"QQQ-261225-500-C",
 "t":4,"p":"10.00","q":"1","S":"BUY","m":false}
```

`depthUpdate`:

```json
{"e":"depthUpdate","E":1762866729459,"T":1762866729358,"s":"QQQ-261225-500-C",
 "U":465,"u":465,"pu":464,"b":[["10.00","10"]],"a":[["10.10","20"]]}
```

`bookTicker`:

```json
{"e":"bookTicker","u":2472,"s":"QQQ-261225-500-C","b":"9.95","B":"10",
 "a":"10.05","A":"20","T":1763041762942,"E":1763041762942}
```

`kline`:

```json
{"e":"kline","E":1762866729459,"s":"QQQ-261225-500-C",
 "k":{"t":1762866720000,"T":1762866779999,"s":"QQQ-261225-500-C","i":"1m",
      "f":0,"L":0,"o":"10.00","c":"10.10","h":"10.20","l":"9.80","v":"5","n":12,
      "x":false,"q":"5000","V":"2","Q":"2020"}}
```

`optionTicker` fields match the REST ticker: `e,E,s,p,P,w,c,Q,o,h,l,v,q,O,C,F,L,n`.

### 7.4 Compatibility aliases

| Legacy/old name | Accepted alias |
|---|---|
| `<underlying>@markPrice` | `<underlying>@optionMarkPrice` |
| `<symbol>@trade` | `<symbol>@optionTrade` |
| `<symbol>@ticker` | `<symbol>@optionTicker` |
| `<underlying>@openInterest@<exp>` | `<underlying>@optionOpenInterest@<exp>` |
| `!symbol` | `!optionSymbol` |
| `!index` | `!index@arr` |

The hub normalizes aliases before routing; the native `/ws` clients keep the existing names.

---

## 8. User data stream

### 8.1 Events

| Event `e` | Payload | Our source |
|---|---|---|
| `ORDER_TRADE_UPDATE` | `{E,T,o:{s,c,S,o,f,q,p,ap,x,X,i,l,z,L,N,n,T,t,b,a,m,R,ot,rp,V}}` | ledger order/fill projection |
| `ACCOUNT_UPDATE` | `{E,T,eq,aeq,b,m,u,i,M}` | ledger account/margin |
| `OVERVIEW_PATCH` | `{E,seq,account?,risk?,positions?,removedPositions?,orders?,removedOrders?,transfers?,settlements?}` | native diff after the connect `SNAPSHOT`; unknown to Binance clients and safely ignored |
| `GREEK_UPDATE` | `{E,T,G:[{u,d,g,t,v}]}` | pricer Greeks |
| `RISK_LEVEL_CHANGE` | `{E,s,mb,mm}` | risk worker (`REDUCE_ONLY`, etc.) |
| `listenKeyExpired` | `{E,listen_key}` | BFF session |

`ORDER_TRADE_UPDATE.o` fields:

| Field | Meaning |
|---|---|
| `s` | option symbol |
| `c` | client order id |
| `S` | order side (`BUY`/`SELL`) |
| `o` | order type |
| `f` | time in force |
| `q` | original quantity |
| `p` | original price |
| `ap` | average price |
| `x` | execution type (`NEW`, `TRADE`, `CANCELED`, `EXPIRED`, `REJECTED`, `AMENDMENT`) |
| `X` | order status |
| `i` | order id |
| `l` | last filled quantity |
| `z` | cumulative filled quantity |
| `L` | last filled price |
| `N` | commission asset |
| `n` | commission (negative = charge) |
| `T` | trade time |
| `t` | trade id |
| `b`/`a` | bid/ask quantity at fill |
| `m` | maker side |
| `R` | reduce only |
| `ot` | original order type |
| `rp` | realized profit |
| `V` | STP mode |

`ACCOUNT_UPDATE` is the aggregate account snapshot (equity, adjusted equity, wallet balance,
position value, unrealized PnL, initial margin, maintenance margin). The BFF no longer emits the
duplicate `BALANCE_POSITION_UPDATE`; the native `OVERVIEW_PATCH` is the precise delta, and
`ACCOUNT_UPDATE.P` carries only the contracts touched by the applied batch.

### 8.2 Listen-key lifecycle

1. `POST /eapi/v1/listenKey` (or the spot/perp/native routes, one shared store) creates a key for
   the authenticated user; one active key per user.
2. Connect to `/private/stream?listenKey=...` (or `/ws/<listenKey>`, or the unified
   `/demo/api/private/stream` alias; pass `afterSeq=`/`cursor=` to replay a retained options
   cursor).
3. `PUT /eapi/v1/listenKey` every ≤60 min; the key expiry resets.
4. `DELETE` closes; local options and desk sockets carrying the key receive `listenKeyExpired`
   and a normal close, and the next handshake fails. An expired key also receives
   `listenKeyExpired` and closes.
5. The BFF maps ledger events to Binance events once per key with `seq`/`fid` dedupe. Options
   reconnects replay a bounded per-user ring strictly after the cursor (512 frames, then
   `SNAPSHOT`; a cursor outside the ring gets `RESYNC` + `SNAPSHOT`); desk reconnects backfill raw
   events from `after_log_index`/`after_ordinal` with exact-once semantics. The REST reads remain
   the authoritative full resync path when a cursor is stale.

### 8.3 Margin/leverage events

The ledger emits a `RISK_LEVEL_CHANGE` when an account crosses close-only or liquidation
thresholds, and a `GREEK_UPDATE` when the pricer publishes a new Greek view. `ACCOUNT_UPDATE`
includes `i`/`M` (initial/maintenance margin). The BFF may add `leverage`/`marginMode` inside
`ACCOUNT_UPDATE` as additive fields; clients must ignore unknown fields.

---

## 9. Native API extensions

These are not Binance endpoints. They expose the options product without pretending to be Binance:

| Endpoint | Purpose |
|---|---|
| `GET /options/v1/chain?symbol=…&limit=…&offset=…&expiry_ts=…&right=…` | bounded chain snapshot: strikes, BBO, last, mark, IV, Greeks, OI, volume, per-row `status`/`tradingStatus`/expiry/cutoff/terms/precision, page `revision`/`updatedSince`, `ETag` and `If-None-Match` → `304` |
| `GET /options/v1/contract?symbol=…` | contract metadata with internal ids, tick/lot, fees and API symbol mapping |
| `GET /options/v1/contracts?underlying=…` | retained contract metadata for historical order/exercise labels, including retired contracts no longer in the live target catalog; `symbol=`/`target=` scopes one contract |
| `GET /options/v1/mark?symbol=…` | mark/IV/Greeks/limits plus additive `underlyingPrice`, `underlyingTsMs` and `healthy` |
| `GET /options/v1/state?symbol=…&user_id=…` | one contract's account/position context (compatibility and focused reads) |
| `GET /options/v1/overview?user_id=…` | **one ledger-wide snapshot**: account, every position, orders, transfers, settlements and aggregate risk; the terminal uses this instead of a per-target state fan-out |
| `GET /options/v1/account?user_id=…&underlying=QQQ` / `GET /options/v1/positions?user_id=…&underlying=QQQ` | underlying-wide account/aggregate margin and positions across contracts without selecting a target; `symbol=`/`target=` keeps the focused per-contract projection |
| `GET /options/v1/margin/quote?symbol=…&user_id=…&side=…&price=…&volume=…&leverage=…&margin_mode=…` | premium/IM/MM, effective leverage, max contracts, required hold and risk epoch |
| `GET /options/v1/orders?user_id=…&open=…&symbol=…&underlying=…&group=…&side=…&expiry_ts=…&limit=…&before=…` | scoped order history or open orders; filters intersect, `limit` 1–512, cursor (`before`/`cursor`) with `X-Options-Next-Before`/`X-Options-Has-More`; `underlying=` includes retained contracts after their live target retires |
| `POST /options/v1/orders` | durable `PlaceOptionIntent`; `202` with the intent status URL |
| `POST /options/v1/orders/batch` | batch durable `PlaceOptionIntent` (1–64 tickets, optionally across contracts); valid commands are grouped per options ledger into one `SubmitBatch`, malformed/rejected rows stay item-local, response is the shared per-item batch envelope (`schema_version:3`, `product:"options"`) |
| `GET /options/v1/orders/{id}?symbol=…` | order/intent state, outbox state and engine sequence |
| `DELETE /options/v1/orders/{id}?symbol=…` | replicated `CancelOptionIntent`; `202` |
| `POST /options/v1/orders/{id}/amend?symbol=…` | replicated `AmendOptionIntent`; `202` |
| `POST /options/v1/orders/cancel/batch` | explicit server-side batch cancel (`orders:[{order_id,symbol?/target?}]`, 1–128 unique ids, optional `wait_ms` ≤2 s); one `GetOrders` read and one `SubmitBatch` of `CancelOptionIntent` per ledger followed by one `WaitOrders` terminal wait per ledger, per-item `BatchOrderResult` results in request order, item-local unknown/foreign/mismatch errors, idempotent terminal rows, allowed in close-only |

Every options target is addressed by its canonical Binance symbol (`QQQ-261225-600-C`). The
lowercase engine/CR target id (`qqq-600c`) is internal: the BFF still accepts `target=` for
operator scripts and target files, but the terminal and status URLs use `symbol=`, and the
`target` field in a response carries the public symbol, never the internal id.

The terminal's options page mirrors Binance's stream-first model: one `/options/v1/overview`
snapshot on load, a refresh when the private user-data stream pushes an order/account change
(250 ms debounce), and a 30 s reconciliation; the public `<underlying>@optionMarkPrice` stream
patches chain rows/tickets every 500 ms; the chain structure is read once every 30 s. It does not
poll `/options/v1/state`, `/options/v1/orders` or `/options/v1/chain` per second.

All native reads are bounded and paginated; no endpoint clones the full chain or every position.
The terminal uses the native chain/contract/mark/state/orders/margin-quote reads; exercise history
and transactions come from `state.settlement` and `state.transfers` until the private user-data
stream lands. Order reads are contract-scoped by `symbol`/`target` and family-scoped by
`underlying`/`group`/`expiry_ts`, with `side` filtering and cursor pagination; `/options/v1/account`
and `/options/v1/positions` accept `underlying=` alone so expiry-rotation snapshots do not require
selecting a contract target.

---

## 10. Mapping to internal services

| API action | Internal call |
|---|---|
| `exchangeInfo` | options ledger/control-plane contract read; cached with ETag |
| `depth`, `trades`, `klines`, `ticker` | market-data engine shadow book, trade ring, TDengine |
| `mark`, `index` | pricer mark view / index source; market-data caches |
| `openInterest` | ledger `instrument_risk`/OI read model |
| `exerciseHistory` | ledger settlement/exercise records; TDengine/Postgres projection |
| `marginAccount`, `position`, `bill` | ledger local reads with `min_seq` barrier |
| `order` POST/DELETE | BFF → ledger `PlaceOptionIntent`/`CancelOptionIntent` → outbox |
| `order` GET/open/history | ledger order projection/intent table |
| `userTrades` | ledger fills/settlements |
| `commission` | ledger fee schedule |
| `listenKey` | BFF session table; user stream maps ledger/engine events |
| Market streams | market-data hub; discovery registration drives `!optionSymbol` |

The BFF never writes the engine directly. The ledger outbox/dispatcher remains the sole engine
writer; the ingestor applies fills and the BFF projects Binance responses.

---

## 11. Compatibility matrix and deviations

| Area | Binance | Our V1 |
|---|---|---|
| Contract type | `CRYPTO_OPTIONS`/`CRYPTO` | `ETF_OPTIONS`/`ETF` for QQQ/USD; opaque strings |
| Contract unit | `unit` base units per contract | QQQ/USD `unit=100`; API quantity is contracts; engine quantity is contracts × 100 shares |
| Order types | `LIMIT` (GTC/IOC/FOK/GTX) | `LIMIT` + `MARKET` extension |
| `postOnly` | `postOnly`/GTX | mapped to GTX/post-only |
| STP | `selfTradePreventionMode` | mapped to engine STP; `NONE` default |
| MMP | `isMmp`, `/mmp*` | later; `-1020` |
| Block trades | `/block/*` | later; `-1020` |
| TradFi contract | `/stock/contract` | later; `-1020` |
| Margin ratios | fixed `initialMargin`/`maintenanceMargin` | policy floors; dynamic stress quote is authoritative |
| Leverage | no order leverage | `leverage`/`marginMode` extension; 5×/8× policy |
| Order status | `NEW`/`ACCEPTED`/`PARTIALLY_FILLED`/...; FAQ spells `CANCELLED` | `NEW`/`ACCEPTED` both open; standard `CANCELED`; clients accept both spellings |
| Batch order | max 10, concurrent, unordered response | max 10, request order preserved |
| Order ID | int64 | ledger id mapped to int64; `engineSequence` extension |
| Fees | `fee` negative/positive; SDK order `fee` is int | order `fee` int for compatibility; exact fees in `userTrades`/`commission`; negative charge |
| History windows | 5 days orders, 3 months trades | configurable retention; default matches or exceeds |
| listenKey | opaque, 60 min | BFF session store, 60 min, same protocol |
| `optionMarkPrice` fields | `e:"markPrice"`, `b/a`, `d/t/g/v`, `hl/ll/vo/rf/P` | long fields `iv/bidIv/askIv`, `delta/theta/gamma/vega/rho`, `im/mm`; alias adapter pending |
| User auth | API key scopes/KYC | API key + numeric user; KYC/withdrawals postponed |
| Withdrawals | wallet API | not in options BFF; spot bridge/deposit only |
| Sub-accounts | supported | later |
| Portfolio margin | supported | later |

Clients that require an exact Binance enum/field can use the compatibility subset; clients that
need leverage/chain/health use the native extensions.

---

## 12. Rate limits and admission

- `exchangeInfo.rateLimits` is authoritative for the Options profile (`REQUEST_WEIGHT`
  2,400/minute). The BFF's unified per-identity limiter shares the same counters across spot
  (`/api/v3/*`), perp (`/fapi/v1/*`), options (`/eapi/v1/*`) and public market-data REST: request
  weight (2,400/min) and order counts (300/10 seconds, 1,200/minute). Every response (success and
  error) carries `X-MBX-USED-WEIGHT-1M`, `X-MBX-ORDER-COUNT-10S` and `X-MBX-ORDER-COUNT-1M`.
  The first over-limit request returns `429` (`-1003` weight or `-1015` order count) with
  `Retry-After: 1` and `retryAfterMs: 1000`; repeated violations while still over limit escalate
  to `418` with the same envelope/headers. `GET /api/v3/rateLimit/order` and
  `/fapi/v1/rateLimit/order` expose the current 10-second/1-minute `ORDERS` counts and limits.
- Per-key/IP weights use the table in §5.5. `ticker` without `symbol` is 40; `depth` depends on
  `limit`; `openOrders` without `symbol` is 40. Order count covers order-mutating requests
  (`POST`/`DELETE /eapi/v1/order`, `/eapi/v1/batchOrders`, `/allOpenOrders`,
  `/allOpenOrdersByUnderlying`) and the equivalent spot/perp routes.
- Private weights: `marginAccount` 3, `bill` 1, `position` 5, `order` POST 0, `order`
  GET/DELETE 1, `openOrders` 1/40, `historyOrders` 3, `userTrades` 5, `batchOrders` 5,
  `allOpenOrders` 1, `allOpenOrdersByUnderlying` 5, `commission` 5, `exerciseRecord` 5,
  `listenKey` 1.
- Order rates are enforced per account/identity; excess returns `429`/`418` with `-1015` and the
  order-count headers (the limiter counts order-mutating requests rather than decrementing on
  fills).
- The BFF admission gate (existing `--max-inflight-writes`) returns `429`/`-1003` before the
  ledger.
- Public market-data reads are bounded by the existing history query semaphores and response caps.

---

## 13. Acceptance gates

| Gate | Evidence |
|---|---|
| Schema compatibility | Public/private responses validate against the official Options SDK models (or a pinned JSON schema) |
| SDK smoke | `binance-sdk-derivatives-trading-options` can call ping/time/exchangeInfo/depth/trades/klines/mark/ticker/index against our test host |
| Auth vectors | HMAC signature vectors, timestamp/replay, invalid key/signature, RSA/Ed25519 optional |
| Order lifecycle | LIMIT GTC/IOC/FOK/GTX, cancel, amend (native), partial fill, reduce-only, STP; ACK/RESULT/FULL with bounded waits |
| Margin extensions | `leverage`/`marginMode` quote/apply parity; `-2010` reasons; 5×/8× caps |
| Batch | 1–10 orders, per-item results, no duplicate client keys |
| User stream | listenKey create/keepalive/expire; order/account/position/Greek/risk events; reconnect resync |
| Market streams | depth `U/u/pu` sync, trade, bookTicker, kline, mark, index, optionSymbol, open interest, ticker |
| Compatibility aliases | old stream names and `/eoptions` base still work |
| Errors | code/HTTP mapping, `Retry-After`, `-1020` for unsupported endpoints |
| Retention | order history 5 days / trade history 3 months (or documented longer) |
| Load | rate-limit weights, 1,024 streams/connection, 5 msg/s control, slow-consumer `1013` |

---

## 14. Open decisions

1. **`MARKET` extension** — keep it on `/eapi` or reserve it for the native endpoint; Binance
   currently exposes LIMIT only.
2. **`ACCEPTED` vs `NEW`** — resolved for this BFF: explicit `PENDING_NEW`/`NEW` lifecycle (both
   treated as open by clients); pin compatibility fixtures as needed.
3. **`RESULT` semantics** — bounded wait (2 s cap); unresolved after the wait returns `202` with
   the explicit pending status, never `REJECTED`.
4. **Order IDs** — ledger id vs a dedicated int64 BFF order id; engine sequence in an extension.
5. **Listen key store** — Postgres session table vs signed token vs control-plane store.
6. **Fixed vs dynamic margin ratios in `exchangeInfo`** — floors vs current effective ratios.
7. **Block trade / MMP / TradFi** — phase and endpoint ownership.
8. **Batch order ordering** — preserve request order (current design) vs Binance's unordered.
9. **Rate-limit profile** — exact per-key/IP weights and burst policy.
10. **Public `exchangeInfo` cache** — ETag/refresh cadence and consistency after listing/expiry.
11. **QQQ/USD asset class** — confirm `ETF_OPTIONS`/`ETF` metadata, 100-share unit, USD fee-asset
    policy and the listing/expiry calendar against the control-plane `TradingSymbol`.

---

## 15. References

- Binance Developer Docs, Derivatives Trading Options:
  <https://developers.binance.com/docs/derivatives/options-trading/> (accessed 2026-12-09).
- Official Python SDK `binance-sdk-derivatives-trading-options`:
  <https://github.com/binance/binance-connector-python/tree/master/clients/derivatives_trading_options>.
- Official Postman collection `Binance Derivatives Trading Options API`:
  <https://github.com/binance/binance-api-postman>.
- Binance Options API FAQ:
  <https://www.binance.com/en/support/faq/detail/fe0be251ac014a8082e702f83d089e54>.
- [`OPTIONS_SYSTEM_DESIGN.md`](./OPTIONS_SYSTEM_DESIGN.md) — components, ledger, BFF and gates.
- [`OPTIONS_MARGIN_AND_LEVERAGE.md`](./OPTIONS_MARGIN_AND_LEVERAGE.md) — leverage/margin extensions.
- [`../MARKET_DATA_WEBSOCKET.md`](../MARKET_DATA_WEBSOCKET.md) — existing WS hub.
- [`../MARKET_DATA_DISCOVERY.md`](../MARKET_DATA_DISCOVERY.md) — dynamic contract registration.
