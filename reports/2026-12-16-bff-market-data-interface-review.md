# BFF and market-data interface review: market-maker and trader recommendations

- **Date:** 2026-12-16 UTC
- **Reporter:** liquidity-rs interface review (read-only subagent analysis)
- **Area:** `matchengine-raft` — BFF REST, private user-data streams, `/md/ws` market data
- **Scope:** suggestion-only report; no exchange or terminal source code was modified.
- **References:** Binance Spot `/api/v3/*`, USDⓈ-M Futures `/fapi/v1/*`, Options `/eapi/v1/*`, and Binance WebSocket stream conventions.

## 1. Executive summary

The exchange already has strong building blocks, but its client API is split across three conventions: legacy `/demo/api/*` (spot/perp, intent-based asynchronous writes, REST event polling), native `/options/v1/*` (options contracts, chain, mark, intents), and partial Binance-shaped `/api/v3/*`, `/fapi/v1/*`, `/eapi/v1/*`. Market data is similarly split: `market_data_system` already exposes a rich Binance-style catalogue on `/md/ws` — including options depth, trades, `optionMarkPrice`, `!index@arr`, `!optionSymbol`, and `optionTicker` (`market_data_system/README.md:570-609`) — yet the options maker polls REST at 1 Hz (`liquidity-rs/src/options/engine.rs:281`, `src/options/client.rs:72-135`) and has no reliable contract-to-feed identity (`reports/2026-12-16-options-feed-and-deeplink.md`).

### Top 5 highest-leverage changes

1. **Make `clientOrderId` and lifecycle states first-class end-to-end.** Persist the client-key → order-id → engine-sequence mapping in the ledger; support query/cancel/amend by `origClientOrderId`; return a single consistent lifecycle (`NEW`/`PARTIALLY_FILLED`/`FILLED`/`CANCELED`/`REJECTED`/`EXPIRED` plus explicit `PENDING_NEW`/`PENDING_CANCEL`/`PENDING_AMEND`). Today spot/perp cancels address orders by `side + price + sequence` (`liquidity-rs/src/venue/model.rs:201-220`), `/api/v3` fabricates `seq-N` client IDs when unknown (`order_system/src/exchange_api.rs:1071-1110`), and options client IDs survive only in an in-process map (`order_system/src/options_api.rs:1020`).
2. **Fix cancel-all/batch scoping and completion semantics.** `/eapi/v1/allOpenOrders?symbol=X` and `/allOpenOrdersByUnderlying` call `options.cancel_all(user, 128)` (`order_system/src/eapi.rs:2272-2345`; `src/options_flow.rs:517-528`), which cancels **every open option order across all contracts** for the user, not just `X` or the underlying. Native `/options/v1/orders/cancel-all` has the same issue (`options_api.rs:610-628`). Cancel and amend always return `202 Accepted` with a possible stuck `cancel_pending` (`options_api.rs:385-439`).
3. **Eliminate options contract/feed identity ambiguity.** Expose `marketDataSymbol`, `targetId`, and the API `symbol` consistently in `/demo/api/backends`, `/demo/api/state`, `/options/v1/*`, `/eapi/v1/exchangeInfo`, and `/md/info`; stop omitting `market_data_symbol` for options (`order_system/src/state.rs:813-818`); treat `/md/info.symbol_id` as opaque (it differs from `contractId`; see `reports/2026-12-16-options-feed-and-deeplink.md`). Then switch the options maker to existing `/md/ws` streams: contract `@bookTicker`, `@depth@100ms`, `@trade`, and `<underlying>@optionMarkPrice` / `!index@arr`.
4. **Unify private user-data streaming.** Merge `/demo/api/private/stream` (spot/perp, `user_id` query, multiplexed assets+events) and `/private/stream?listenKey=` (options) into one Binance-compatible user-data stream with listen keys across products, snapshot+diff, replay cursor, and complete order/fill events carrying `clientOrderId`.
5. **Complete read-side parity and explicit status/error contracts.** Add real fill/trade history (current `/eapi/v1/userTrades` fabricates one aggregate row per order with `time: now_ms()` and hardcoded `liquidity: "TAKER"`, `eapi.rs:1946-2007`), paginated `openOrders`/`historyOrders`/`allOrders`/`myTrades`, underlying-wide options positions/account, shared error schema with retryability, and explicit `tradingStatus` (`TRADING`/`CLOSE_ONLY`/`SETTLING`/`EXPIRED`) with expiry cutoff timestamps.

## 2. Current-state gaps

| Interface | Current behavior (evidence) | MM / trader pain | Binance reference | Recommended change | Prio |
|---|---|---|---|---|---|
| Spot/perp place | `POST /demo/api/orders` returns `200` or `202 Accepted` + `Retry-After: 1` + `Location: /demo/api/orders/{intent_id}` for `pending_submit` (`order_system/src/api.rs:394-413`; `liquidity-rs/src/venue/http.rs:88-91`); `/api/v3/order` returns `503 -1001` while pending (`exchange_api.rs:792-801`) | Every quote requires intent polling (`execution.rs:1631-1658`); no synchronous RESULT/FULL; pending latency stacks ladders | `POST /api/v3/order` and `POST /fapi/v1/order` with `newOrderRespType=ACK\|RESULT\|FULL` | Bounded server wait (`waitMs`, default RESULT) returning ACK/RESULT/FULL; `202` only when truly unresolved; idempotent retry | P0 |
| Options place | `POST /options/v1/orders` supports `wait_ms` up to 300 s and returns `OrdersPending` (`options_api.rs:111-181,270-354`); `/eapi/v1/order` waits 1 s only for RESULT, 0 for ACK, LIMIT only (`eapi.rs:1594-1743`) | Blocking long-polls tie up BFF workers; eapi ACK/RESULT does not guarantee bind/fill visibility; no FULL fills | `POST /eapi/v1/order` ACK/RESULT | Cap wait safely (~1–2 s), return explicit `PENDING_NEW` + `orderId`/`intentId`, push terminal/fill events on user stream | P0 |
| Cancel/amend | Spot/perp addressed by `side+price+sequence` (`venue/model.rs:210-220`); options `DELETE/POST` always `202` (`options_api.rs:385-439`); `cancel_pending` can persist | Cannot cancel by client ID reliably across restarts/replicas; stuck cancel hides terminal state; no atomic replace | `DELETE /api/v3/order` by `orderId`/`origClientOrderId`; `POST /api/v3/order/cancelReplace`; options `DELETE /eapi/v1/order` | Durable lookup by `origClientOrderId`; return `CANCELED`/`AMENDED` or explicit pending state + eventual event; atomic cancel-replace for spot/perp | P0 |
| Mass cancel / batch | eapi mass cancel is ledger-wide across all contracts (`eapi.rs:2272-2345`, `options_flow.rs:517-528`); batch max 10 (`eapi.rs:2010+`); `/demo/api/orders/cancel/batch` is single-target | Catastrophic accidental cancels across expiries/underlyings; >128 open orders leave residue; 10-order cap forces loops | `DELETE /eapi/v1/allOpenOrders?symbol=`, `/allOpenOrdersByUnderlying`, `/fapi/v1/allOpenOrders`, `/api/v3/openOrders` | Scope strictly by `symbol`/`underlying`/`group`/`side`; return per-order outcomes `{cancelled,pending,errors}`; loop until empty or cursor; raise batch size | P0 |
| Order/position reads | `/options/v1/orders` ignores `symbol`/`target` and returns ledger-wide orders (`options_api.rs:246-268`; `client.rs:137-170`); `/options/v1/positions` requires a contract target and filters locally (`options_api.rs:518-533`, `options_flow.rs:438-445`); eapi `openOrders` queries each target with 128 cap; `/demo/api/state` orders cap 200 (`state.rs` `MAX_STATE_ORDERS`, `OrdersView.truncated`) | No single account/position snapshot across expiry rotation; symbol-filtered order query leaks other contracts; truncated open orders | `GET /eapi/v1/position?underlying=`, `/eapi/v1/openOrders`, `/fapi/v2/positionRisk`, `/api/v3/openOrders` | Add `GET /options/v1/positions?underlying=QQQ` and `GET /options/v1/account?underlying=` without `symbol`; apply `symbol`/`underlying` filters; cursor pagination, never silent truncation | P0 |
| Fill history | `/eapi/v1/userTrades` aggregates per order, `time=now_ms()`, `liquidity="TAKER"`, `tradeId=orderId` (`eapi.rs:1946-2007`); `historyOrders` terminal-only, symbol-required, limit clamp 512, no time/ID paging (`eapi.rs:1896-1945`); spot `/api/v3/myTrades`, perp `/fapi/v1/userTrades\|allOrders` absent | Cannot reconcile maker rebates, per-fill PnL, or audit fills; no accurate time ordering | `/api/v3/myTrades\|allOrders`, `/fapi/v1/userTrades\|allOrders`, `/eapi/v1/userTrades\|historyOrders`, `/bill\|income` | Fill ledger keyed by `(log_index, ordinal)` tradeId with price/qty/fee/asset/maker-taker/realized/time/orderId/clientOrderId; cursor + `startTime/endTime/orderId` filters | P0/P1 |
| Private events | Desk `/demo/api/private/stream` (assets + normalized events) and options `/private/stream?listenKey=` are separate protocols (`private_stream.rs:43-70`; `options_private.rs:1406-1530`, 60-min listen key); BFF trusts `user_id` on desk sockets | Two integrations; options order client IDs come from in-memory map; reconnect/replay differs per product; no unified fill/account event | Binance user-data streams per product (`listenKey`, `executionReport`, `ORDER_TRADE_UPDATE`, `ACCOUNT_UPDATE`) | One private stream implementation (aliases per product), listenKey everywhere, snapshot then diffs, replay cursor, `clientOrderId` on every order/fill event | P0/P1 |
| Errors / status / expiry | `/demo/api` uses `{error:{kind,message,leader_id,leader_addr}}` (`api.rs:551-559`); `/api/v3` and `/eapi/v1` use `{code,msg}` (`exchange_api.rs:151-208`; `eapi.rs:361-378`); perp `close_only` gate not reflected in BFF `phase` (see `reports/2026-12-16-perp-ingestor-amend-fill-page-validation.md`); options expiry cutoff is client-side only (`options/engine.rs`) | Bots cannot distinguish retryable vs terminal; still submit into `target_closed`; no venue cutoff/settlement signal | Numeric error codes, 4xx/5xx, `Retry-After`, negative balances/limits errors | Shared envelope `{code,msg,kind,retryable,retryAfterMs,data}`; `tradingStatus` + `expiryDate/lastTradeTs/settlementTs/cutoffTime` in exchangeInfo/state; consistent `-2010`/contract-not-trading rejection | P0 |
| Identity / precision | Multiple IDs: `target`/`targetId`, `symbol`, `contractId`, `optionsTarget`, `/md/info symbol_id`, `marketDataSymbol`; options `marketDataSymbol` missing in `/demo/api/backends` (`state.rs:813-818`); field casing differs (`priceTick` vs `price_tick`, `qtyStep` vs `stepSize`) | Feed subscription can bind to wrong contract (documented bug); bots must hardcode mapping tables | Binance `symbol` as sole public key, `exchangeInfo` filters `priceTick/stepSize` | Canonical uppercase API `symbol`; keep `targetId` as alias; publish `marketDataSymbol` and terms everywhere; `/md/info` include `contractId/targetId` | P0 |
| Options market data | Hub already serves option depth/bookTicker/trade/optionMarkPrice/OI (`market_data_system/README.md:570-609`), but maker uses REST `chain`, `mark`, and per-contract `/demo/api/state` for BBO at 1 s (`options/client.rs:99-135`, `options/engine.rs:281`); chain rows flicker causing retire/re-add churn (see `reports/2026-12-16-options-feed-and-deeplink.md`) | 1 s stale BBO/marks; crossing amends; quote churn and wasted cancels | `/eapi/v1/depth\|trades\|mark\|index\|ticker\|klines`; WS `@depth@100ms\|500ms`, `@bookTicker`, `@optionTrade`, `optionMarkPrice` | Expose feed symbol; subscribe maker to `/md/ws` option depth/bookTicker/trade + `optionMarkPrice`; add chain `revision`/`updatedSince` snapshot; keep REST fallback | P0 |
| Spot/perp market data | `/md/ws` is the terminal/conflated profile (bookTicker/partial depth conflated ~100 ms; `trading_terminal/README.md:79`; hub README); maker subscribes `bookTicker`, `depth@100ms`, `trade`, `markPrice@1s` with `id:1` and ignores acks (`venue/ws.rs:77-89,168-170`); local gap clears book and waits for venue `resync`, no REST snapshot (`adapter/data.rs:328-334`; `venue/book.rs:101-130`); no `/api/v3/depth\|trades\|aggTrades\|ticker`, `/fapi/v1/depth\|trades\|fundingRate` on BFF | MM latency/contention with terminal conflation; gap recovery depends on venue; trader cannot fetch REST snapshots/aggregates/klines for spot/perp | Fast `/ws/<symbol>@<stream>`, combined `/stream?streams=`, REST `/api/v3/depth` with `lastUpdateId`, `/api/v3/aggTrades`, `/fapi/v1/depth`, `premiumIndex` | Offer explicit fast non-conflated profile to bots; ack/id correlation; client REST snapshot fallback on gap; add REST market-data projection endpoints | P0/P1 |
| Rate limits | `/eapi/v1` has 1-minute weight budget + `X-MBX-USED-WEIGHT-1M` and `Retry-After` only on 429 (`eapi.rs:250-265,361-378`); no order-count limits or spot/perp weight headers; eapi extra headers for rate limit | MM requote/cancel bursts can hit 429 unpredictably; no `/rateLimit/order` visibility | `X-MBX-USED-WEIGHT-1m`, order-count limits, 429/418, `Retry-After` | Unified per-key weight + order-count headers on all product APIs; document semantics; expose `/rateLimit/order`; honor wait hints | P1 |

## 3. Proposed BFF REST interface improvements

### Route and symbol conventions

Treat `/api/v3/*` (spot), `/fapi/v1/*` (perp), and `/eapi/v1/*` (options) as the canonical external surfaces; keep `/demo/api/*` and `/options/v1/*` as compatibility aliases during migration. Use `symbol` as the primary key everywhere, accepting current aliases (`product`, `target`, `targetId`) with a documented precedence. For options, `symbol` = `QQQ-261225-640-C`; `targetId` is the BFF target; `marketDataSymbol` = `qqq-640c`; never require clients to compare `contractId` with `/md/info.symbol_id`.

### Order lifecycle and response contract

- Require/preserve `newClientOrderId`/`clientOrderId` on every place; idempotency keyed by `(user, product, symbol, clientOrderId)` persisted in the ledger: same params replay returns the original order/result, different params returns `409` (`duplicate_client_key`).
- Support `newOrderRespType=ACK|RESULT|FULL` and `waitMs` (default `1000–2000`, max small; `0` = ACK). Response always includes `orderId`, `intentId`, `clientOrderId`, `symbol`, `status`, `isWorking`, `transactTime`, `updateTime`, and `fills[]` for FULL (`tradeId`, `price`, `qty`, `commission`, `commissionAsset`, `maker`).
- Use explicit lifecycle enum: `PENDING_NEW`, `NEW`, `PARTIALLY_FILLED`, `FILLED`, `PENDING_CANCEL`, `PENDING_AMEND`, `CANCELED`, `REJECTED`, `EXPIRED`. `202 Accepted` only when the engine outcome is still unknown after `waitMs`; never turn timeout/5xx into rejection.
- Cancel/amend accept `orderId` or `origClientOrderId`, return terminal result when completed within wait or explicit pending state plus eventual stream event. Add atomic `POST /api/v3/order/cancelReplace` and keep `/options/v1/orders/{id}/amend` with the same result contract.
- Batch/cancel-all: `POST /api/v3/order/batch` / `/fapi/v1/batchOrders` / existing `/eapi/v1/batchOrders` up to 50–100 with per-item `{code,msg,orderId,clientOrderId}`; `DELETE /api/v3/openOrders`, `/fapi/v1/allOpenOrders`, `/eapi/v1/allOpenOrders?symbol=`, `/eapi/v1/allOpenOrdersByUnderlying?underlying=`, plus native `DELETE /options/v1/orders?underlying=&group=&symbol=&side=&expiryTs=` returning `{cancelled:[], pending:[], errors:[]}` and iterating/cursoring until no open orders remain.

### Queries, fills, pagination, expiry metadata

- `GET /options/v1/orders?user_id=&symbol=&underlying=&open=&limit=&cursor=` must actually filter by symbol/underlying; `GET /options/v1/positions?user_id=&underlying=QQQ` and `/options/v1/account?user_id=&underlying=QQQ` must not require selecting a contract, so expiry rotation does not break snapshots.
- Add `/api/v3/allOrders`, `/myTrades`, `/fapi/v1/allOrders`, `/userTrades`, `/income`; fix `/eapi/v1/userTrades` and `/historyOrders` to use real fill time/tradeId/liquidity/fees, filters `orderId/fromId/startTime/endTime/limit`, and cursor pagination.
- Extend exchangeInfo/state/phase with `tradingStatus` (`TRADING`, `CLOSE_ONLY`, `SETTLING`, `EXPIRED`, `HALTED`), `expiryDate`, `lastTradeTs`, `settlementTs`, `cutoffTime`, `priceTick`/`stepSize`/`multiplier`; add chain `revision`/`ETag`/`updatedSince` to stop retire/re-add churn.
- Error schema: `{code, msg, kind, retryable, retryAfterMs, data}` with Binance codes where applicable (`-1001`, `-1021`, `-1100/-1102`, `-1121`, `-2010`, `-2011`, `-2013`, `-4164` price band, contract-not-trading) and consistent HTTP status; `Retry-After` on 429/503; `X-MBX-USED-WEIGHT-1M` and order-count headers on all products. Keep `X-Demo-Action` only for browser demo writes.

## 4. Proposed market-data interface improvements

### Stream naming and subscription model

Standardize on Binance names: `<symbol>@bookTicker`, `<symbol>@depth@100ms`, `<symbol>@trade`, `<symbol>@aggTrade`, `<symbol>@kline_1m`, `<symbol>@markPrice@1s`; options `<symbol>@optionTrade`/`@trade`, `<underlying>@optionMarkPrice`, `!index@arr`, `!optionSymbol`, `<symbol>@optionTicker`, `<underlying>@optionOpenInterest@<expiry>`. Support raw `/ws/<stream>` and combined `/stream?streams=a/b` with `{stream,data}` wrapper and SUBSCRIBE/UNSUBSCRIBE/LIST_SUBSCRIPTIONS echoing `id`, returning errors `{code,msg,id}`; document both terminal conflated `/md/ws` and **exact fast profile** `/ws/<symbol>@...` for market makers. Add missing Binance aliases: `@depth@500ms` for options, `<underlying>@index`, `@markPrice` alias for perp, options `markPrice` field aliases (`e:"markPrice"`, `iv/bidIv/askIv`, Greeks, BBO `bo/ao`, `h`).

### Depth protocol and recovery

Keep subscribe-time `depthSnapshot` (`"e":"depthSnapshot","E","s","lastUpdateId","bids","asks"`) and incremental `depthUpdate` (`"e","E","s","U","u","b","a"`) with Binance rules: drop `u <= lastUpdateId`; first update requires `U <= lastUpdateId+1 <= u`; thereafter `U == previous u + 1`. On source/client gap emit `resync {reason}` followed by a fresh snapshot (hub already supports this; `market_data_system/README.md:698-710`). Add REST snapshot fallbacks `GET /api/v3/depth?symbol=&limit=`, `/fapi/v1/depth`, `/eapi/v1/depth` returning `{lastUpdateId,bids,asks,T}`; document client behavior (clear book, re-fetch snapshot or wait for `depthSnapshot`, reject stale deltas). BookTicker `{u,E,s,b,B,a,A}`; trades with stable `t` derived from `(log_index, ordinal)` (already implemented), `m` + `E,T`; add `aggTrade` with `a,p,q,f,l,T,m`. Perp mark frames already carry `e:"markPriceUpdate",E,s,p,i,P,r,T,healthy,epoch` (`liquidity-rs/src/venue/ws.rs:24-40`); expose REST `premiumIndex/fundingRate/openInterest`. Every frame must carry event time `E` and symbol `s`; sequenced frames carry `u`/`lastUpdateId`; document clock sync via `/api/v3/time` and `/eapi/v1/time`.

### Heartbeat, reconnect, user-data stream, REST fallbacks

Adopt Binance lifetime/ping/pong, 24 h connection limit, 5 control msgs/s, close code `1013` for slow consumers (already present in hub), fast-profile cross-symbol SUBSCRIBE rejection code `2`. For private data, unify around listenKey + one socket semantics: `POST/PUT/DELETE /api/v3/userDataStream`, `/fapi/v1/listenKey`, `/eapi/v1/listenKey` (native `/options/v1/private/listen-key` remains alias), socket emits `SNAPSHOT` then `executionReport`/`ORDER_TRADE_UPDATE` (`e,E,s,c,C,o,S,X,i,q,p,z,Z,T,t,fee,feeAsset,m,orderId,intentId,eventId`), `ACCOUNT_UPDATE`/`outboundAccountPosition`, `listenKeyExpired`, expiry/settlement events; reconnect resumes from `after_log_index/after_ordinal` (desk hub already supports cursor backfill) so no duplicate or lost fills. Expose REST fallback `/api/v3/depth|trades|aggTrades|klines|ticker/24hr|ticker/bookTicker` and `/fapi/v1/depth|trades|klines|premiumIndex|fundingRate|openInterest` via the `/md/*` or BFF gateway; `/md/info` should include `marketDataSymbol`, `contractId`, `targetId`, tick/step/lot precision.

## 5. Roadmap, tradeoffs, and acceptance checks

### P0 — before next expiry/release

- Durable `clientOrderId` lookup + cancel/amend-by-clientOrderId.
- Unified lifecycle responses with bounded wait and ACK/RESULT/FULL.
- Fix `/options/v1/orders` symbol filtering and add underlying-wide positions/account.
- Fix mass-cancel/batch scoping and per-order results.
- Surface `tradingStatus`/`CLOSE_ONLY`/expiry cutoff and `marketDataSymbol` everywhere.
- Switch options maker to existing `/md/ws` option book/trade/mark streams and fast non-conflated depth.
- Fix `/eapi/v1/userTrades`/`historyOrders` to produce real fill-level records.

### P1

- Unified private user-data stream with listenKey + cursor replay across products.
- Atomic cancel-replace and larger batches.
- Full pagination/time filters on all order/fill endpoints.
- REST market-data parity (`/api/v3/depth|trades|aggTrades|klines|ticker`, `/fapi/v1/depth|trades|premiumIndex|fundingRate`, `/eapi/v1/historicalTrades|depth|trades`).
- Unified rate-limit/order-count headers and `/rateLimit/order`.
- Shared error envelope; options chain revision/delta; client-side REST snapshot fallback on depth gap.

### P2

- Optional WebSocket trading API, OCO/order lists, MMP, portfolio/SPAN margin views.
- Wider kline intervals, all-market streams, richer liquidation/ADL and options risk analytics.
- Full Binance SDK drop-in auth/signing.

### Tradeoffs and backward compatibility

Keep `/demo/api/*` and `/options/v1/*` as translating aliases; add fields and `schema_version` bumps rather than renaming existing fields. Default `waitMs=0` preserves current 202 behavior for old bots while new clients opt into RESULT/FULL; document the mass-cancel scoping fix as a bug fix that changes destructive behavior. Keep terminal `/md/ws` conflation for UI, add explicit fast mode for bots. Dual-publish the persisted ledger client-key mapping on events so existing in-memory adapters keep working across replicas. Any Binance `/fapi` or `/api/v3` addition should be additive and clearly labelled subset/projection (no fabricated IDs, times, or liquidity).

### Acceptance tests / contract checks

**Market maker**

1. Place with `newClientOrderId`; response has `orderId/intentId/clientOrderId/status`; retrying same key after BFF restart returns the same order, never duplicates; query/cancel by `origClientOrderId` works on another replica.
2. Cancel/amend by clientOrderId returns terminal state within `waitMs` or explicit pending state; user stream later emits terminal `CANCELED/AMENDED` carrying `clientOrderId`; no order stays `PENDING_CANCEL` without event.
3. `DELETE allOpenOrders?symbol=A` and `cancel-all?underlying=QQQ` leave orders on other symbols/underlyings intact; >128 orders are fully cancelled; batch of 50 returns per-item success/errors.
4. Options order list `?symbol=A` returns only A; `positions?underlying=QQQ` returns all contracts without selecting a target; expiry rollout keeps account/margin/position snapshots working.
5. Fast WS streams deliver non-conflated bookTicker/depth/trade/optionMarkPrice; injected sequence gap produces `resync` + snapshot or client REST snapshot recovers cleanly; reconnect with after-cursor replays missed private events exactly once.
6. Expired/cutoff/close-only contract rejects new risk with documented code and `CLOSE_ONLY` status while cancel/reduce-only still succeeds.

**Trader**

7. Binance-shaped place/cancel/query/openOrders/allOrders/myTrades/historyOrders/userTrades support time/ID/cursor pagination and return real tradeId, fill time, maker/taker, fee/asset.
8. REST depth snapshot and WS `lastUpdateId/U/u` are consistent; `/api/v3` and `/fapi/v1` depth/trades/ticker/mark endpoints return expected shapes; `exchangeInfo` symbol/status/expiry/marketDataSymbol matches `/md/info` and `/eapi/v1/exchangeInfo`.
9. Every error uses the shared envelope with correct HTTP status/code and `retryable`/`Retry-After`; ambiguous timeout never reports `REJECTED`.
10. One listenKey user-data connection receives `executionReport`/`ORDER_TRADE_UPDATE`/`ACCOUNT_UPDATE` with `clientOrderId` and event cursor; disconnect/resume has no gaps or duplicates; listenKey rotation/expiry emits `listenKeyExpired`.
