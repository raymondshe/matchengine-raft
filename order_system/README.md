# 🧾 Order entry — Spot, Perpetual, Options and Delivery futures

> **Shared service:** one stateless order-entry BFF for [Spot](../README.md#spot-service),
> [Perpetual](../README.md#perpetual-service), [Options](../README.md#options-service) and
> [Delivery futures](../README.md#delivery-futures) targets.

A standalone order-entry BFF for running `matchengine-raft` nodes. It runs as a **separate
process** in `order_system/`; the engine binary is not modified. The product-facing REST/WS map is
[`docs/API_REFERENCE.md`](../docs/API_REFERENCE.md); this README covers the current implementation
and lab workflow.

The service is an Actix Web BFF (`order_system/src/`) that exposes the JSON/WebSocket API and calls
every internal engine/ledger API over gRPC. It follows engine leadership through `leader-addr` metadata
  and uses the compact `MatchEngineApi`/`LedgerApi` postcard payloads. Periodic state/book polls
  prefer a non-leader `engineMembers` address; after a write the BFF passes that write's log index
  as `min_applied_index`, so a follower read waits for the write or the client falls back to the
  leader. Ledger reads use `LedgerReadMode::PreferFollower` and the client's `seq` watermark, so
  balances and intents can be served by a voter without going through the leader on every poll.
  Authoritative perp/delivery account reads (`/api/v1/perp/account`) and the private-stream
  SNAPSHOT bypass the 1 s poll cache and coalesce concurrent uncached `GetUserState` calls per
  `(user, asset)`; a shared result is reused only when its launch `min_seq` satisfies the caller's
  watermark. The combined public state view and the embedded demo console were removed; the
  terminal receives its initial user snapshot from the private stream and uses scoped
  `/api/v1/*` reads. `wait_ms=0` `/api/v1/events` pages share a 10 ms serialized cache; long-poll
  requests and local writes bypass or clear it. Event pages default to a 100-event window (max
  1,000) and page with `after_log_index`/`after_ordinal`; `/api/v1/backends` returns a sanitized
  public catalog (no engine/ledger addresses or target routing ids) and shares the resolved
  catalog cache against options/delivery ledger applied sequences, target phases and the catalog
  revision, while `/options/v1/overview` and `/options/v1/orders` cache serialized bodies against
  the options ledger applied sequence and catalog revision. Options sequence probes are coalesced
  per ledger for 5 ms and cleared on local writes, and `/options/v1/chain` coalesces
  pricer/ledger reads for 100 ms with ETag/304 handling. The options catalog uses typed
  row/overview serializers.
  Outbound engine and ledger gRPC channels are built on a process-wide multi-thread
  `order-grpc` transport runtime (`ORDER_SYSTEM_GRPC_WORKERS`, default 2–4 workers) instead of an
  Actix worker's single-thread runtime, so tonic channel drivers are not pinned to one worker;
  the client cache uses a short synchronous mutex and the first write attempt moves its encoded
  payload rather than cloning it.
  Ledger-only waits (place/cancel/amend/options and
  batch binds) poll `GetOrder` adaptively at 250 µs, 500 µs, 1 ms, 2 ms, 5 ms, then 10 ms, and
  spot amend returns once the ingestor's `Amended` apply clears `pending_amend` with no fixed
  post-confirm settle sleep.
  The desk reads bounded engine pages instead of copying the full book: `/api/v1/book` uses the
  side and stop `orderbook_*` pages plus `orderbook_counts`, grid price discovery uses the top depth
  level, and private-event owner fallback reads a single order by sequence. Freeze/settlement and
  linear-perpetual margin estimates live in
  `order_system/src/freeze.rs`.

**Multi-product by default.** The BFF is multi-ledger: a spot target uses
`ledgerAddr`/`ledgerTarget`, a perpetual target uses
`perpLedgerAddr`/`perpInstrument`/`perpTarget`, an options target uses
`optionsLedgerAddr`/`optionsContract`/`optionsTarget`, and a delivery target uses
`deliveryLedgerAddr`/`deliveryContract`/`deliveryTarget`/`deliveryMarkAddr`; one process serves all
four. A perp target uses ledger-only entry by default: `perp-dispatcher` is the sole engine writer and
`perp-ingestor` applies fills to positions. The inline perp write remains only as the `orderEntry:
"inline"` migration fallback. The perp ledger provides the position/margin core (isolated margin,
PnL, liquidation price, per-instrument risk index, funding sweeps, insurance registration), the
lease/coalescing/multi-target/amend path, the mark-based TP/SL decision log and the D21
sequence→cell router. Perp amend is ledger-only: the BFF returns a pending amend and the
ingestor confirms the replicated `Amended` event. Conditional TP/SL orders are accepted by the perp
ledger (`PlacePerpConditional`/`CancelPerpConditional`) and triggered by the perp mark worker;
`type: "Market"` selects market-at-trigger (a positive `price` is the hold reference while the
stored engine order is a zero-price market order), and `ConditionalOrderView.order_type` reports it.
The spot `/api/v1/assets` wallet read aggregates every spot-ledger asset advertised by the target
catalog (including perp bridge USDT, options USD and delivery base coin), so the terminal Wallet shows the full spot
account and validates transfers against the real source balance.
`perp-bridge` moves collateral between the spot escrow and the perp account with crash-safe
idempotent legs and a `bridge_not_backed` risk gate; `delivery-bridge` does the same for the
delivery cell's base coin. The trading terminal's **Wallet** page is backed
by `POST /api/v1/wallet/transfer`, `GET /api/v1/wallet/transfers` and
`GET /api/v1/perp/positions`, covering spot, perpetual, delivery and options accounts so a user can
deposit, trade and withdraw from the browser. See `trading_terminal/` for the UI; the page polls
only the spot pairs plus the selected perp/delivery/options accounts instead of all 82 option contracts.
`GET /api/v1/perp/account` carries the same positions, conditionals, transfers and risk from one
cached per-user `GetUserState` read. The terminal receives its initial user snapshot over `/api/v1/private/stream` and
uses the scoped endpoints for writes/fallback reconciliation. The
full V1 stack is [`scripts/demo-perp-mvp.sh`](../scripts/demo-perp-mvp.sh); see
[`docs/perp/PERPETUAL_MVP.md`](../docs/perp/PERPETUAL_MVP.md). The index/mark service, funding,
liquidation/ADL, conditional TP/SL, the perp control-plane flow, the operations path and
router/ingestor scale and the #46g per-cell read-budget residual round out the service. Options V1 is also
available ([survey](../docs/options/OPTIONS_SYSTEM_SURVEY.md)): the options BFF, the
`OptionLedgerService` control-plane cell and the chain-first terminal complete the stack. An options
target reserves premium/stress IM through the options ledger, the options
dispatcher remains the sole engine writer, and the BFF serves both native `/options/v1` reads and
a Binance-compatible `/eapi/v1` REST surface. The terminal uses `/eapi/v1/depth|trades` as its
book/tape fallback when the dedicated options market-data feed is not proxied.

**Delivery futures** use the separate
[`delivery_ledger/`](../delivery_ledger/README.md) Raft cell per collateral coin with inverse
(base-coin-margined) accounting and no funding. A delivery target reserves base-coin collateral via
`PlaceDeliveryIntent`; `delivery-dispatcher` is the sole engine writer and `delivery-ingestor`
applies ordered fills. The BFF gates new risk on the replicated contract lifecycle
(`listed`/`trading`/`close_only`/`expiry_halt`/`settling`/`settled`/`delisted`) and the live
`delivery-mark` health/freshness/provenance/price-band view, rejects live-mode mock-only marks and
recent mark jumps beyond `maxMarkDeviationBps`, allows reduce-only reduction in `close_only`, and
quotes inverse initial/maintenance margin plus base-coin fees. Native delivery reads are exposed on
`/delivery/v1/{contracts,mark/{symbol},positions,account,orders,settlements}`; order entry, cancel,
amend, conditionals, state and wallet transfers reuse the shared `/api/v1/*` routes with
`product: "delivery"` and `delivery` economics, and delivery collateral moves through the same
`/api/v1/wallet/transfer` path (`account: "delivery"`).

Spot, Perpetual, Options and Delivery futures each use **their own engine process and order book**. One engine
process trades exactly one symbol (one option contract for options), and the pair script's Spot
EUR/USD uses `fee_asset_policy = received` while the linear Perpetual BTC/USDT uses `quote`, so
the two cannot share a book.

## ⚡ Measured latency

Canonical live-API baseline measured **2026-12-27** (`14:26Z` canonical run) on OrbStack
(`match-quickstart`, `liquidity-rs` bots stopped, probe user 3; source `f1e2ade` plus the
2026-12-27 working tree; order BFF `matchengine-order-system:0.0.41-67finish3`; engine shards
`matchengine-raft:0.0.41-67finish1` with every-append async WAL + `RAFT_CORE_WORKERS=2`;
spot/perp/delivery ledgers `0.0.41-wait1`, options ledger `0.0.41-wait2`). The harness runs in
separate client processes with a persistent `httpx.Client` and one persistent private WebSocket
per product: `liquidity-rs/scripts/bench_mm_latency.py` (80 read samples/endpoint, 20 single
cycles/product, 12 × 10-order batches, events `limit=100`) and
`bench_private_ws_latency.py` (30 cycles/product, 1 ms REST bound polling). Full provenance,
gates, raw-ingress tables and caveats are in
[`docs/PERFORMANCE.md`](../docs/PERFORMANCE.md#canonical-hft-gates-and-live-order-api-baseline-2026-12-27).

| BFF path | Canonical 2026-12-27 finish result |
|---|---:|
| State read p50 — spot / spot `fresh=1` / perp / delivery / options | **0.50 / 0.91 / 0.51 / 0.50 / 0.49 ms** (p99 2.47 / 1.22 / 1.01 / 1.06 / 1.07 ms) |
| Book / assets spot / backends / events spot | p50 **0.71 / 0.93 / 0.54 / 0.55 ms**; events p99 1.04 ms, 100-event page (backends p99 10.17 ms host outlier) |
| 16-worker polling — raw `http.client` ingress: state spot / state perp / events spot | **11,114 / 10,424 / 7,841 rps**; p50 **1.17 / 1.31 / 1.70 ms**, p90 **2.10 / 2.21 / 2.84 ms** |
| 16-worker polling — canonical `httpx`: state spot / state perp / events spot | **3,126 / 2,432 / 2,797 rps**; p50 **4.43 / 5.46 / 4.80 ms**, p90 **7.37 / 9.23 / 8.21 ms** (`/health` floor 4.69/8.05 ms) |
| Single waited place — spot / perp / delivery / options | p50 **9.45 / 9.02 / 4.63 / 5.04 ms** (spot/perp includes 5 ms REST polling; delivery/options include ticket `wait_ms`; dedicated wait harness place 4.46–5.31 ms p50) |
| Single amend / cancel — spot / perp / delivery / options | amend p50 **5.49 / 4.99 / 4.93 / 1.52 ms**; cancel p50 **5.59 / 4.93 / 4.51 / 1.35 ms** |
| 10-order batch — delivery / options server-wait bound | p50 **6.45 / 8.98 ms** (p99 9.03 / 11.16 ms); spot/perp HTTP accept 1.79 / 1.66 ms, async all-bound client poll 21.17 / 18.70 ms (fresh-client/5 ms poll harness) |
| Native options batch cancel (`POST /options/v1/orders/cancel/batch`) | **6.95 ms** p50 / **9.14 ms** p99 dedicated run (canonical run 8.69/13.78 with host outlier; 5 contracts, 10 orders); steady accept 80-sample p50 1.45 / p99 5.19 ms |
| Private WebSocket place WS — spot / perp / delivery / options | p50 **5.76 / 5.12 / 7.61 / 1.52 ms**; amend WS **5.25 / 5.47 / 5.34 / 0.25 ms**; cancel WS **4.99 / 4.45 / 4.72 / 0.26 ms**; zero missing WS events |
| BFF hops `bff_ledger` / `bff_outbox_wait` / `bff_total` | p50 **0.30 / 4.19 / 0.85 ms**; p99 **1.44 / 10.49 / 8.39 ms** |

**Readiness gates:** sequential reads now sit at 0.47–1.06 ms p50 with rare host p99 outliers;
raw-ingress 16-worker state/events meet their targets while the canonical `httpx` client path
sits at its `/health` floor; options accept meets p50 and 20-sample p99 (80-sample p99 5.19 ms),
but waited orders and batch-cancel p50 remain above target; engine 5k service p99 4.43 ms and
four-node every-append async WAL p50 12.08 ms remain open. Earlier `0.0.41-wait2` / `opt67g4` /
`67h7` / `67i1` partial follow-up runs are retained as dated historical measurements in
[`docs/PERFORMANCE.md`](../docs/PERFORMANCE.md#historical-live-order-api-latency-2026-12-26-hft-pass-and-2026-12-27-partial-follow-ups);
the finish pass added async WAL overlap, two OpenRaft core workers, front-door upstream
keep-alive, coalesced options sequence/chain/backends caches and 10 ms poll-coalescing JSON TTLs.

## 🚀 Run

The pair script builds both binaries, starts a Spot engine and a separate Perpetual engine, configures
Spot EUR/USD and Perpetual BTC/USDT, and then starts the order BFF:

```shell
../scripts/demo-pair.sh
```

Defaults: demo `127.0.0.1:24400`, Spot engine `127.0.0.1:24401` (gRPC `25401`), Perpetual engine
`127.0.0.1:24402` (gRPC `25402`), data in `/tmp/matchengine-raft-demo-pair`. Override them with
`DEMO_ADDR`, `SPOT_ADDR`, `PERP_ADDR` and `DEMO_PAIR_DATA_DIR`. Ctrl-C stops the demo and both
engines; an explicit `DEMO_PAIR_DATA_DIR` is reused rather than wiped.

The BFF API is at `http://127.0.0.1:24400/api/v1`; start `trading_terminal/` against it for the
browser UI.

The minimal OrbStack quickstart (`./scripts/quickstart-orbstack.sh`) publishes this BFF at
`http://127.0.0.1:18081/api/v1` through the shared ingress front door. The quickstart
`OrderSystem` allows up to three replicas (`autoscaling.maxReplicas: 3`, CPU request `100m`),
and `python3 scripts/order-system-soak.py --base-url http://127.0.0.1:18081 --health-url
http://127.0.0.1:24301 --sockets 148 --duration 30` soaks 148 private sockets across all targets
while probing `/health` and `/ready` and loading the catalog (port-forward `24301:24301` first).

For the complete laptop spot+perp stack (both ledgers, engines, market data, terminal and the
spot/perp simulators), see
[docs/RUNBOOK.md](../docs/RUNBOOK.md#spot-perpetual-and-options-simulators).

For a Spot-only desk, start and initialize one engine first:

```shell
cargo run --bin matchengine-raft -- \
  --id 1 \
  --http-addr 127.0.0.1:24301 \
  --data-dir /tmp/matchengine-raft-demo \
  --instance-prefix demo \
  --snapshot-interval-ms 0

curl -s -X POST http://127.0.0.1:24301/init \
  -H 'Content-Type: application/json' -d '[]'
```

Then start the BFF with only the Spot backend:

```shell
cargo run --manifest-path order_system/Cargo.toml -- \
  --addr 127.0.0.1:24300 \
  --engine 127.0.0.1:24301 \
  --engine-id 1
```

The BFF API is at `http://127.0.0.1:24300/api/v1`; start `trading_terminal/` against it for the
browser UI.

- All REST errors use the shared `{code,msg,kind,retryable,retryAfterMs,data}` envelope with
  Binance numeric codes; 429/503 add `Retry-After: 1`, timeouts are 504/-1007/`timeout` and never
  `REJECTED`, and `/api/v1/*`/`/options/v1/*` keep the legacy `error` wrapper alongside the
  shared top-level fields.
- `--addr`: BFF API address.
- `--health-addr <addr>`: optional dedicated health/readiness listener (for example
  `0.0.0.0:24301`). It runs on its own OS thread and answers `/health` and `/ready` from atomics,
  isolated from Actix workers, the private push hubs and the dynamic-target reloader; the main
  listener keeps both routes for local compatibility. The operator renders it on `port + 1`
  and exposes a `health` container/Service port for kubelet probes and port-forwarding.
- `--workers <n>`: Actix worker threads (`0` = default). The operator pins `2..8` from the CPU
  limit so a one-vCPU quota does not leave a single event loop for every API request and push hub.
- `ORDER_SYSTEM_GRPC_WORKERS`: worker threads for the shared outbound gRPC transport runtime
  (default `2..=4`, clamped to available CPUs; idle threads do not consume CPU).
- `--backlog <n>`: main HTTP listener TCP backlog (default 4096; the Actix default is 1024).
- `--max-inflight-requests <n>`: process-wide cap for concurrent non-probe requests (default
  1024; `0` disables). Excess requests get a retryable `503` shared envelope with
  `kind: "overloaded"` and `Retry-After: 1`; `/health`, `/ready` and `/metrics` are exempt.
- `--shutdown-timeout-ms <ms>`: Actix graceful shutdown timeout after drain (default 15000,
  `100..=60000`); keep it below the pod termination grace period (the renderer uses 30 s with a
  5 s `preStop`).
- `--drain-delay-ms <ms>`: window after SIGTERM during which `/ready` already reports `503` and
  non-probe requests get a retryable `503 draining`, while the listener stays open for the
  readiness flip/proxy removal (default 1000, max 5000).
- `--require-shared-listen-keys`: fail startup unless `--nats-url` is set and the JetStream KV
  bucket can be opened. The renderer adds this whenever the system's effective `maxReplicas` is
  above one, so a multi-replica pod never starts ready with process-local keys.
- SIGTERM drain contract: `/ready` returns `503 {"ready":false,"draining":true}` while `/health`
  stays `200`; new non-probe requests receive `503` with the shared envelope (`code: -1001`,
  `kind: "draining"`, `retryable: true`, `Retry-After: 1`); desk and options private WebSockets
  close with `1012`/`"server draining; reconnect"` (never `listenKeyExpired`, which is reserved
  for key deletion/expiry); `/metrics` reports `order_draining`,
  `order_http_rejected_draining_total`, `order_private_socket_drain_total`,
  `order_listen_key_backend{backend="nats"|"local"}` and `order_listen_key_errors_total`.
- `--targets <file>`: JSON file with one target per engine/symbol. Every instance serves every
  user and can select every target; Kubernetes load-balances across identical replicas.
- `--engine`: HTTP/member address of the legacy Spot engine target; the gRPC port is derived as
  `port + 1000`.
- `--engine-id`: that node's Raft id.
- `--perp-engine`: optional HTTP/member address of a **second** engine for the legacy Perpetual target.
- `--perp-engine-id`: the perpetual node's Raft id (default 1).
- `--perp-ledger-addr`: optional perp-ledger API address for the legacy Perpetual target. When set,
  the BFF reserves perp margin through the perp ledger instead of using the demo-only overlay.
- `--perp-instrument`: replicated perp instrument id (default 1).
- `--perp-target`: perp-ledger engine target id; defaults to the spot `--ledger-target` when set.
- `--options-engine`: HTTP address of an engine serving one options contract; adds an options
  target to the desk.
- `--options-engine-id`: that engine's Raft id (default 1).
- `--options-ledger-addr`: options-ledger API address. Required with `--options-engine`.
- `--options-contract`: replicated option contract id served by that engine (default 1).
- `--options-target`: options-ledger engine target id; defaults to the target-id hash.
- `--options-pricer-addr`: optional `options-pricer` address for chain/mark/IV/Greeks/index reads.
- `--options-underlying`: underlying API code for the legacy options target (default `QQQ`).
- `--options-market-data`: optional market-data-service address for `/eapi/v1/klines`.
- `--options-api-key user=secret[:mm]`: repeatable HMAC key for the `/eapi/v1` private routes.
- `--options-api-allow-user-id`: explicit demo fallback that trusts the unsigned `userId` query.
- `--options-api-max-weight`: per-minute request-weight budget (default 2400).
- `--options-underlying`: Binance underlying (`QQQ`, `QQQUSD`, `btc/usdt`; default `QQQ`).
- `--options-market-data`: optional market-data-service address for `/eapi/v1/klines`; the target
  id is used as the market-data symbol unless the target sets `marketDataSymbol`.
- `--options-api-key user=secret[:mm]`: repeatable API key for private `/eapi/v1` routes; `:mm`
  marks a market-maker key eligible for the market-maker margin mode.
- `--options-api-allow-user-id`: demo-only fallback that accepts a raw `userId` on private
  `/eapi/v1` routes; off by default.
- `--options-api-max-weight`: per-minute `/eapi/v1` request-weight budget (default 2400).
- `--ledger-addr`: optional ledger API address. When set on a spot target, the BFF uses ledger-only
  order entry by default: it creates the intent and returns `202` with the intent status URL; the
  ledger dispatcher performs the engine write asynchronously. `--ledger-target` sets the stable
  ledger target id; pass the same value to the clearing worker's `--target` (the default is a hash
  of the target id). The client follows a follower's leader hint for writes.
- `--order-entry`: `auto` (default; ledger when `--ledger-addr` is set), `ledger` (force the
  single-writer dispatcher path) or `inline` (migration fallback that writes the engine from the
  BFF).
- `--projection-database-url` (`PROJECTION_DATABASE_URL`): PostgreSQL projection read model used by
  `/api/v3/allOrders`, `/api/v3/myTrades`, `/fapi/v1/allOrders`, `/fapi/v1/userTrades` and
  `/fapi/v1/income`. When unset those routes keep the retained ledger/engine-window fallback. The
  stream is derived from the shard endpoint's first DNS label (or `projectionStream` on a target /
  ledger shard); credentials belong in a Kubernetes Secret. Reads use a bounded four-connection
  pool with client and `statement_timeout` deadlines, filter/time/order/cursor/limit predicates are
  pushed into PostgreSQL keyset pages, grid reads are narrowed to one strategy's deterministic
  child order-id range, and perp `realizedPnl` comes from the projected fill row instead of
  replaying the account's lifetime fills. The projection read path includes the target-scoped
  filled-notional join and a numeric `(time_ms, trade_id)` income cursor; the projectors backfill
  and fall back zero timestamps from deterministic grid child orders so `time`/`updateTime` are
  always valid.
- `--order-wait-ms`: optional wait for the dispatcher to bind a mutation (default `0`). `0` returns
  as soon as the ledger intent is durable; a positive value waits up to that deadline for the
  engine sequence and `202`s on timeout. A placement can override it per request with the optional
  `wait_ms` body field (`0..=2000`, capped at 2 s); the live `ledger-probe` uses `wait_ms: 1` to force and verify
  the timeout path.
- User-ID ranges are not enforced in the process. Deployments are stateless and any replica
  serves any user; per-user state would live in a sharded store (design-level, see
  `docs/GATEWAY_ROUTING.md`).

`--targets` format:

```json
{"targets":[
  {"id":"gbpusd","label":"GBP/USD","engine":"127.0.0.1:21002","engineId":1,"product":"spot",
   "ledgerAddr":"127.0.0.1:27000","ledgerTarget":11},
  {"id":"btcusdt","label":"BTC/USDT","engine":"127.0.0.1:21001","engineId":1,"product":"spot"},
  {"id":"perp-btcusdt","label":"BTC/USDT Perp","engine":"127.0.0.1:21003","engineId":1,
   "product":"perpetual","perpLedgerAddr":"127.0.0.1:27200","perpInstrument":1,"perpTarget":1},
  {"id":"qqq-options","label":"QQQ Options","engine":"127.0.0.1:21004","engineId":1,
   "product":"options","optionsLedgerAddr":"127.0.0.1:27400","optionsContract":1,
   "optionsTarget":1,"optionsPricerAddr":"127.0.0.1:24810",
   "marketDataAddr":"127.0.0.1:24800","marketDataSymbol":"qqq-options",
   "optionsUnderlying":"QQQ","optionsExpiryTs":1798156800000,
   "optionsStrike":"600","optionsRight":"call"},
  {"id":"btcusd-261225","label":"BTCUSD_QUARTER","engine":"127.0.0.1:21301","engineId":1,
   "product":"delivery","deliveryLedgerAddr":"127.0.0.1:7500","deliveryContract":1,
   "deliveryTarget":1,"deliveryMarkAddr":"127.0.0.1:7505",
   "deliveryExpiryTs":1798185600000,"deliveryLastTradeTs":1798185600000,
   "deliverySettlementTs":1798185605000,"deliveryContractType":"currentQuarter",
   "deliveryDisplayAlias":"BTCUSD_QUARTER","deliveryMultiplier":"100",
   "marketDataAddr":"127.0.0.1:24800","marketDataSymbol":"btcusd-261225"}
]}
```

Generated options targets from `OptionLedgerService` set `engineId: 0` (a valid member ordinal used
as the initial leader hint); `optionsTarget`/`optionsContract` carry the replicated ids. Dynamic
options targets also carry a root `catalogRevision`, a `groups` array and per-target `group`/
`phase`/`chainRevision`/`liveRevision` from the operator's `LiveContract` projection;
`chainRevision` is the per-family revision. The reload log prints the catalog revision, and the
target set still swaps only on a content change. Targets may also carry `optionsMultiplier`; the
BFF publishes canonical `symbol`, `targetId`, `contractId`, `marketDataSymbol`, option terms and
camelCase precision (`priceDecimals`/`priceTick`/`quantityDecimals`/`quantityStep`/`stepSize`/
`quoteDecimals`) in `/api/v1/backends` and the public `exchangeInfo`/`delivery/v1/contracts` documents (with the legacy snake_case aliases
and `id`/`target` kept), resolving effective precision from the replicated symbol config or ledger
contract when a target file omits it. Delivery targets additionally publish `delivery_ledger`,
`delivery_contract`, `delivery_target`, `delivery_expiry_ts`/`delivery_last_trade_ts`/`delivery_settlement_ts`,
`delivery_contract_type`, `delivery_display_alias` and `delivery_multiplier` in `/delivery/v1/contracts`;
`/delivery/v1/*` resolves a target by id, public symbol, display alias or contract
id. All three `exchangeInfo` documents expose the same canonical
identity and precision plus `tradingStatus` (`TRADING`/`CLOSE_ONLY`/`SETTLING`/`EXPIRED`/`HALTED`)
and, for options, `expiryDate`/`lastTradeTs`/`settlementTs`/`cutoffTime` (from `optionsExpiryTs`/
`optionsLastTradeTs`/`optionsSettlementTs`/`optionsCutoffTime`). For options the `tradingStatus`
is resolved from the replicated contract status (plus phase/cutoff) on `/api/v1/backends`, `/delivery/v1/contracts`,
`/eapi/v1/exchangeInfo`, `/options/v1/contract` and `/options/v1/chain` (chain rows also carry the
raw `status`), so a `listed`/`PENDING` contract reports `HALTED` on every surface; one ledger-wide
`contracts()` read per ledger seeds the catalog metadata cache with a bounded timeout. `/eapi/v1/exchangeInfo`'s
`targetId` is the internal target id, not the public contract symbol. The phase overlay is refreshed in a
background coalesced task (bounded concurrency, one shared lazy options-ledger client per ledger
address across the whole chain), so `/api/v1/backends` and exchangeInfo never
await a 146-contract ledger fan-out; per-target event watchers also run off the Actix worker
runtime. `GET /ready` reads the atomic target count and returns immediately. The BFF overlays the
replicated ledger close-only gate for spot, perp, options and delivery onto `phase`/`tradingStatus`; an
option contract not trading (or past its last-trade cutoff) rejects new risk with `-2010`
(`reason: contract_not_trading`); delivery targets enforce the same lifecycle gate and mark
health/staleness/provenance/deviation/price-band policy before reserving base-coin collateral
(rejecting mock-only marks and jumps over `maxMarkDeviationBps`), returning typed `delivery_*`
errors (`delivery_contract_not_trading`, `delivery_mark_stale`, `delivery_mark_unhealthy`,
`delivery_price_band`, …) with the shared error envelope;
`/options/v1/margin/quote` and `/options/v1/orders` apply the
same contract-status gate before quoting or creating an intent (`400 options_contract_not_trading`,
reduce-only only while the ledger accepts reduction). Native `/options/v1/chain` rows carry
per-contract `status`/`tradingStatus`, terms and precision plus page `revision`/`updatedSince`, an
`ETag` header and `If-None-Match` → `304`. The BFF publishes `phase`/`chainRevision`/`group`/`marketHours` on the
three Binance-style `exchangeInfo` documents (and `/api/v1/backends`); the
terminal refreshes that catalog on tab visibility, at the next market-hours open/close boundary,
or after a `target_closed` rejection (no dedicated target-phase endpoint), re-seeds the chain only when the family revision or structure
changes, and blocks new risk on a close-only/settling group; `feed_pending` remains orderable,
matching the BFF risk-phase gate. For a ledger-enforced spot target, the BFF overlays the
replicated ledger close-only gate read over `GetTargetStatus` (500 ms cache): closed →
`close_only`, unreadable → `unavailable`, otherwise the configured phase; `/api/v1/backends`
and `/api/v3/exchangeInfo` (`status: BREAK`) all agree, and the terminal disables
new spot risk with a banner and humanized `target_closed` error. Optional per-target `marketHours`
(rendered from `TradingSymbol.spec.marketHours`) overlays a regular-session calendar for ETFs such
as SPYI/USD: when closed, `/api/v1/backends` and exchangeInfo report `phase: closed` and
`tradingStatus: CLOSED`, the BFF rejects new place/batch/amend/preview calls with `target_closed`
before reserving holds, cancels remain allowed, and every catalog surface carries the calendar plus
`nextOpenTs`/`nextCloseTs`. Startup and hot reload validate the calendar; the engine fingerprint
ignores it so holiday edits do not reconfigure the engine. The calendar math and its unit tests
live in `src/market_hours.rs`. The same projection adds
`optionsExpiryTs`, `optionsStrike` and `optionsRight`, so `GET /eapi/v1/*` can resolve a contract
symbol to its target from the catalog with no ledger read. A legacy target without those three
fields keeps the per-backend contract fallback.

Every target is an independent engine process/cluster with its own symbol and book. The trading
terminal's market selector lists all targets; changing it switches the book, events, orders and
freeze estimates without restarting the process. The same stateless BFF can therefore place orders
on every configured engine/symbol. The Kubernetes control plane renders one
Deployment/Service/PDB/HPA for the whole `OrderSystem` and passes the same target list to it;
`spec.shards` is capacity metadata used to render per-shard alias Ingresses, not one workload per
range. The control plane **order systems** page shows the BFF API base URL; it does not proxy
order entry.

Each engine must already be initialized and have a leader before its product accepts orders. The
demo can start earlier; it shows a "no leader" banner per backend. Point each flag at a leader for
the freshest book; if pointed at a follower, writes/events still forward, but local `/read` views
may lag.

## 🧪 Demo flow

1. **Symbol** — review or configure the selected product's symbol before its first accepted order.
   Spot and Perpetual have independent configurations and lock separately.
2. **Trade** — choose **Spot** or **Perpetual**; the product selects its own backend and book. Place
   a limit/market order, watch that book's depth/open orders, and see the write result and its
   immediate events. The ticket previews the estimated freeze before submit; clicking an order
   shows the estimated freeze plus the maker/taker deliveries, fees and funding rule, or the
   perpetual leverage, position, notional, margin and fee.
3. **Full book** — press **Refresh full book** to load the active product's best-price rows,
   aggregated price levels and parked stops (each response is capped at 200 rows), with each
   order's estimated freeze. This is a manual debug view; it is not part of the 1 s poll.
4. **Events** — follow the active backend's replicated `/events` cursor, filter by kind/side/order,
   click an event for its raw JSON, pause/resume, and reset the cursor. Cursors are stored per
   product, node and symbol. A retained-window gap is reported instead of silently skipped.

Fee fields take decimal rate fractions, not basis points: `0.001` = 10 bps = 0.1%, and
`0.002` = 20 bps = 0.2%. The maker side pays the maker rate; the taker side pays the taker rate.

## 💰 Freeze and settlement estimates

The engine is balance-agnostic: it reports fills and fees but holds no accounts, freezes or
balances. The desk therefore estimates what an order system following
[`docs/spot/FEE_DEDUCTION.md`](../docs/spot/FEE_DEDUCTION.md) §6.6 would reserve and settle:

- the frozen asset and amount for every open order, parked stop and ticket preview,
- the assets each side of a fill delivers and receives, plus the fee amount, fee asset, signed rate
  and how clearing funds it,
- an aggregate freeze per asset across the open book.

Estimates use exact `Fixed` arithmetic, round up to asset precision/lot, and are computed by the BFF
from the replicated `SymbolConfig`, the order fields and the entered fee rates. The ticket preview
uses the worse of the maker/taker rates for a restable limit order because it may rest or cross;
market, IOC/FOK and stop tickets use the taker rate only. A base-volume market order uses the worst
visible level its size can sweep on the relevant side plus a 10 bps protection buffer as its
reference; when that side is empty it falls back to the last trade, and without either it shows no
estimate and a reason. A limit ticket never borrows a reference price. Every figure is labelled a
demo estimate — it is not engine state and the engine never enforces it.

**Perpetual.** A Perpetual target points at its own engine/book (BTC/USDT in
`scripts/demo-pair.sh`). It has two modes:

- **demo overlay** when `perpLedgerAddr` is absent: the BFF only estimates linear quote-margined
  margin and tracks leverage in process memory;
- **perp-ledger enforced** when `perpLedgerAddr` is present: the BFF reserves perp margin through
  `PlacePerpIntent`, binds the engine sequence, and exposes the perp collateral account and
  positions. The spot ledger is not involved.

The overlay math is: Buy opens a long,
sell opens a short, and leverage is an integer `1..=100` (default 10). The preview and order detail
show:

```text
notional       = max(quote_amount, base_amount * reference_price)
initial_margin = notional / leverage
fee            = notional * selected_rate
freeze         = ceil_quote(initial_margin + fee)     // buffer = 0
```

A perpetual backend requires `fee_asset_policy = quote`; on a `received`/`base` symbol the preview
shows a reason and the write returns `400` before Raft. That is why the pair script configures Spot
EUR/USD as `received` but Perpetual BTC/USDT as `quote`. Resting perp orders use maker economics;
the ticket preview uses the worse of maker/taker. The perpetual engine still matches an ordinary
cash order for its configured symbol — it has no product, leverage or margin field. In enforced
mode the perp ledger owns the isolated margin hold, perp account and position state; the demo
treats margin as ledger-owned rather than a local estimate. The BFF reads positions and the mark
from the perp ledger; `perp-ingestor` applies engine fills, so positions update in the running
stack. The funding-index sweep, live funding schedule, liquidation/ADL execution, mark-price risk
decisions and position/risk views are available. For perp ledger targets the BFF resolves each
resting order's leverage and reduce-only flag from the replicated ledger order when projecting
`/api/v1/perp/account` / openOrders `desk` economics, so per-order freeze/IM estimates survive BFF restarts and out-of-process
dispatcher binds; the in-memory leverage map remains the fallback for inline demo targets. See
[`docs/spot/FEE_DEDUCTION.md`](../docs/spot/FEE_DEDUCTION.md) §6.6.3 for the general derivative policy and
[`perp_ledger/README.md`](../perp_ledger/README.md) for the perp service. Perp-ledger reads carry a
per-cell weighted read budget; an exhausted ledger returns `RESOURCE_EXHAUSTED`, which the BFF maps
to HTTP `429 perp_read_budget` with the ledger's retry hint.

**Delivery futures.** A Delivery target points at one engine symbol per contract and a
`DeliveryLedgerService` cell. The BFF reserves base-coin collateral through `PlaceDeliveryIntent`
before any engine write: initial margin comes from the contract's inverse tier schedule, the
integer contract count is multiplied by the USD contract multiplier, and the hold covers the
worst-case base-coin fee (`max(maker, taker)`). Reduce-only delivery orders post no initial margin
and hold only that worst-case fee reserve in both the ticket freeze estimate and the ledger
(placement, conditional and amend); the fee reserve is released when the order terminates.
Limits, tick/step multiples and max leverage come from the replicated contract spec; risk-increasing
orders are rejected when the contract lifecycle or live mark is unhealthy/stale or outside the
price band. `close_only` accepts reduce-only orders only, while `settling`/`settled`/`delisted`
reject new risk. The ticket and state projection carry a `delivery` estimate block with the
contract side, base-coin margin, fee and hold; resting delivery orders resolve their terms from
the replicated ledger. The mark is read from `delivery-mark`, and the ledger enforces the same
contract-status and mark gates.

## 🧾 Ledger service

The production authority for balances is the separate [`ledger/`](../ledger/README.md) service, not
this demo process. It is an OpenRaft-replicated, in-memory, double-entry ledger:

[![Order system, clearing and match engine — ledger integration](../docs/order-clearing-engine.png)](../docs/order-clearing-engine.html)

- `available` and `held` buckets per user/asset, with deposits, withdrawals, reserves, releases and
  transfers;
- implemented `PlaceIntent`/cancel/amend and an in-ledger outbox, so reserve + intent + submit record
  commit in one Raft entry while the engine submission remains an idempotent saga step;
- `SettleFill`/`SettleBatch` for both sides, fees/rebates, partial fills and event-id dedupe;
- engine event ingestion with a durable cursor, blocking on unknown sequences or overflowed fields;
- a binary gRPC `Submit`/`SubmitBatch`/`GetAccount`/`GetOrder`/`GetOrderBySequence`/`GetCursor`/`PendingOutbox` API with versioned postcard payloads;
- persistent state-machine snapshots and a node binary.

When `ledgerAddr`/`--ledger-addr` is set for a spot target, the default is ledger-only order entry:
the BFF calls `PlaceIntent`/`CancelIntent`/`AmendIntent` and never writes the engine. The ledger
dispatcher is the sole engine writer; it submits with the deterministic `intent:<id>` key and binds,
confirms or rejects in the ledger. Placement ends at the durable reservation: the BFF returns
`202 Accepted` with `intent_id` and `status_url` without waiting for the engine write. Poll
`GET /api/v1/orders/{intent_id}?target=<target>` until the ledger reports a terminal or open
state. `--order-wait-ms N` opts into waiting up to N ms for the bound result; a request body may
override it with `wait_ms`. Retry with the same
`client_order_id`; never use a new key after a durable reserve. When a caller opts into waiting,
the BFF issues one additive ledger `WaitOrders` RPC (per shard) and blocks on the ledger's
applied-sequence watch until the requested submit/cancel/amend predicate completes or its
deadline expires; there is no client polling loop against a new ledger. Older ledgers that
return `Unimplemented` fall back to the previous adaptive polling (`GetOrder`/`GetOrders`,
250 µs→1 ms through the bind window, then 2/5/10 ms). The ledger event ingestor must be running
because it applies ordered fills and terminal cancel events, and the ledger `dispatcher` drains
a committed intent if the BFF dies. When a dispatched amend has not been confirmed by an ordered
event, the dispatcher reconciles the live engine order and completes or retries the amend, and a
cancel against a stuck pending amend resolves the live engine order directly instead of waiting
forever. Ledger-backed open-order reads suppress rows whose ledger intent is terminal or missing;
an unbound resting engine order can still be cancelled by engine sequence after an owner check,
which provides a supported cleanup path for orphan orders left by earlier state.

`POST /api/v1/orders/batch` supports spot, perpetual and delivery targets: it validates the
same-target tickets (max 64, unique `client_order_id`), reserves every intent in one ledger
`SubmitBatch` RPC and Raft entry per user shard, and in the inline rollback path writes one engine
`Batch` and binds every resting sequence with one ledger batch. Ledger mode returns a per-item
`pending_submit` result; a positive per-ticket `wait_ms` (or `--order-wait-ms`) waits for all
intents using one ledger `WaitOrders` RPC per shard, falling back to one coalesced `GetOrders`
read per shard attempt against an older ledger. The options ingestor in the combined worker
supervisor runs one independent long-poll loop per option target, so an idle target cannot delay
another contract's engine event (for example an amend confirmation).
`POST /api/v1/orders/cancel/batch` records up to 128 cancels in one ledger batch in ledger mode for
spot, perp and delivery; the dispatcher performs the engine cancels and the ingestor applies the
terminal events. Inline perp/delivery cancel batches fall back to sequential engine cancels.
Options expose `POST /options/v1/orders/batch` (up to 64 tickets, optionally across contracts;
valid items are grouped per ledger into one `SubmitBatch`, malformed rows stay item-local) and the
`/eapi/v1/batchOrders` POST/DELETE routes batch across contracts through the same ledger batch
path; native scoped mass-cancel batches each page of cancels. `POST /options/v1/orders/cancel/batch`
cancels an explicit list of up to 128 unique option order ids (optionally across contracts): one
`GetOrders` read and one `SubmitBatch` per options ledger, a positive `wait_ms` (cap 2 s) waits on
one `WaitOrders` watch for terminal/cancel-dead outcomes, and per-item `BatchOrderResult` rows
stay in request order with unknown/foreign/mismatched rows item-local. Batch amend is not offered;
use batch cancel + batch place to replace ladders, while single-order amend remains available.
Batch execution follows `--batch-max` (default 1 = one engine write per intent; 128 = one engine
`Batch` and one ledger `Batch` per claimed page).

**Migration fallback:** `--order-entry inline` (or `"orderEntry":"inline"` on one target) restores the
older `PlaceIntent -> engine write -> bind` path. The default `auto` uses the ledger whenever
`ledgerAddr` is set; the inline path exists only for a controlled rollback. The handoff contract and
failure rules are in [`docs/ENGINE_WRITE_OWNERSHIP.md`](../docs/ENGINE_WRITE_OWNERSHIP.md).

The standalone spot dispatcher and the inline migration fallback are available; the replicated
claim/lease is persisted in snapshot v7. The spot ledger ships `ledger/src/bin/projector.rs`
(transactional batches + checkpoint + append-only order/fill history); the perp ledger ships
`perp_ledger/src/bin/perp-projector.rs` with its own `perp_*` history tables and `ProjectionFeed`
RPC. A separate clearing policy service is still not implemented. **One BFF process can serve all four ledgers:** spot targets use
`ledgerAddr`, perpetual targets use `perpLedgerAddr`, options targets use `optionsLedgerAddr`, and
delivery targets use `deliveryLedgerAddr`/`deliveryMarkAddr`. Perp and delivery placement are
ledger-only: the BFF returns the durable pending intent, `perp-dispatcher`/`delivery-dispatcher`
performs the engine write and binds/rejects it, and `perp-ingestor`/`delivery-ingestor` applies
ordered fills to positions. `orderEntry: "inline"` keeps the older BFF write→bind fallback for
a controlled migration. The spot, perpetual, options and delivery ledgers keep independent
wire/snapshot versions. Spot enforcement still requires base-volume orders and a Received/Quote fee policy (a
Base-policy sell holds quote collateral, which the current spot intent model does not represent). Deposits are an admin/custody
operation, not a demo route; seed the ledger before enabling enforcement. Existing resting makers
must also be ledger intents, because a fill for an unmapped maker sequence blocks the ingestor;
`scripts/cancel-engine-orders.py` clears a pre-intent book before a target starts at the engine
tail.
Engine and ledger clients are gRPC only; setting `MATCHENGINE_HTTP_WRITES=0` disables the engine's
JSON order-write routes.

The demo derives ledger asset ids by hashing the symbol's base/quote codes; a production deployment
should use the shared asset registry (a later step).

The current implementation contract is [`ledger/README.md`](../ledger/README.md); the condensed
design decisions and historical blueprint are
[`docs/spot/IN_MEMORY_ASSET_MANAGEMENT.md`](../docs/spot/IN_MEMORY_ASSET_MANAGEMENT.md) and
[`docs/spot/LEDGER_RAFT_IMPLEMENTATION.md`](../docs/spot/LEDGER_RAFT_IMPLEMENTATION.md).

### Borrowed exchange-style REST API

The BFF also exposes a small Binance-style `/api/v3/*` subset for clients that already use those
conventions. This is a local adapter only: it does not call Binance, use Binance credentials or
depend on a Binance client. The demo is unsigned (`X-MBX-APIKEY`, `timestamp`, `recvWindow` and
`signature` are accepted but ignored), and the account is selected with the extension parameter
`userId` (default 0).

| Method | Path | Notes |
|---|---|---|
| POST | `/api/v3/order` | `symbol`, `side`, `type`, `quantity`/`quoteOrderQty`, `price`, `stopPrice`, `timeInForce`, `goodTillDate`, `icebergQty`, `newClientOrderId`, `newOrderRespType` (`ACK`/`RESULT`/`FULL`), `waitMs` (0..=2000), `userId`. Supports `LIMIT`, `MARKET`, `STOP_LOSS`, `STOP_LOSS_LIMIT` and `LIMIT_MAKER`; `TAKE_PROFIT*` is rejected. |
| POST | `/api/v3/order/cancelReplace` | Atomic cancel-then-place (`STOP_ON_FAILURE`/`ALLOW_FAILURE`), resolving the old order by `cancelOrderId` or `origClientOrderId`; returns the replacement order or `409` before placement when `STOP_ON_FAILURE` cannot cancel. |
| POST/DELETE/GET | `/fapi/v1/order` | Perp equivalent of the order routes with the same response types, lifecycle, `waitMs` cap and `origClientOrderId` lookup. |
| DELETE | `/api/v3/order` | `symbol` plus `orderId` or `origClientOrderId`. A ledger-unbound resting engine order found by `orderId` is cancelled directly after owner verification. |
| GET | `/api/v3/order` | `symbol` plus `orderId` or `origClientOrderId`. |
| GET | `/api/v3/openOrders` | Optional `symbol`; all spot targets otherwise. User-scoped rows include additive `desk` (`order`, `economics`, `leverage`, `parked`) and `X-Desk-State-Version`; does not read the full state/book. Ledger-backed targets omit terminal intents and unbound engine rows. |
| DELETE | `/api/v3/openOrders` | Required `symbol`; cancels every open order for `userId` on that symbol (paged past 200) and returns `{symbol,cancelled,pending,errors}` per-order outcomes. Optional `side` narrows the cancel. |
| GET | `/api/v3/account` | Ledger balances for `userId`; optional `symbol`. |
| GET | `/api/v1/perp/account` | User-scoped perp/delivery account, positions, mark/risk, conditionals, transfers and ledger `seq`. |
| GET | `/api/v3/exchangeInfo` | Symbol filters from the replicated symbol config. |
| GET | `/api/v3/time` | Server time in milliseconds. |
| GET | `/api/v3/depth` | Public book snapshot (`symbol`, `limit`; `lastUpdateId`, `bids`, `asks`). |
| GET | `/api/v3/trades` | Recent fills, oldest-first (`limit`). |
| GET | `/api/v3/historicalTrades` | Fills at/after `fromId`, oldest-first (`limit`). |
| GET | `/api/v3/aggTrades` | Aggregate fills per taker order/price (`a,p,q,f,l,T,m,M`). |
| GET | `/api/v3/klines` | Proxies market-data `/klines` history with `symbol` rewritten to the feed symbol. |
| GET | `/api/v3/ticker/24hr`, `/api/v3/ticker/bookTicker` | Engine-window ticker and top-of-book snapshots (single `symbol` or all spot targets). |
| GET | `/api/v3/allOrders` | User order history across all lifecycle states (`orderId?` exact, `fromId?` created-seq floor, `startTime?`/`endTime?`, `limit` 1..=1000, `cursor`/`before` exclusive created-seq) with durable `clientOrderId`/`intentId` and `X-Next-Cursor`/`X-Has-More`; reads `spot_order_history` when the projection URL is configured, otherwise the retained ledger intents. |
| GET | `/api/v3/myTrades` | User fill history (`orderId?` exact, `fromId?` inclusive trade-id floor, `startTime?`/`endTime?`, `limit`, `cursor`/`before` exclusive trade-id) with real `tradeId`/`orderId`/`clientOrderId`, fees, timestamps, buyer/maker flags and cursor headers; reads `spot_fills` when the projection URL is configured, otherwise the retained engine event window. |

Public perpetual market-data routes use the same conventions with `symbol` resolution across
`btcusdt`, `btcusdt-perp` and the canonical `BTCUSDT-PERP`/`BTCUSDT` forms:

| Method | Path | Notes |
|---|---|---|
| GET | `/fapi/v1/depth`, `/fapi/v1/trades`, `/fapi/v1/historicalTrades`, `/fapi/v1/aggTrades` | Book/trade projections (`lastUpdateId`, `E`/`T`, oldest-first trades/aggregates). |
| GET | `/fapi/v1/klines` | Market-data `/klines` proxy. |
| GET | `/fapi/v1/ticker/24hr`, `/fapi/v1/ticker/bookTicker` | Perp ticker and top-of-book snapshots. |
| GET | `/fapi/v1/premiumIndex`, `/fapi/v1/fundingRate`, `/fapi/v1/openInterest` | Mark/index/funding/OI from the configured mark service, the market-data `/fapi/v1/premiumIndex` fallback, or the replicated risk checkpoint. `fundingRate` returns the latest observation with `fundingTime`/`fundingRate`/`markPrice`; `openInterest` returns `{symbol,openInterest,time}`. |
| GET | `/fapi/v1/openOrders` | Optional perp/delivery `symbol`; user-scoped open orders/stops with additive `desk` metadata and `X-Desk-State-Version` cursor header. |
| GET | `/fapi/v1/allOrders` | Perp user order history with the same pagination/filter rules as `/api/v3/allOrders`; reads `perp_order_history` when the projection URL is configured, otherwise the retained ledger intents. |
| GET | `/fapi/v1/userTrades` | Perp user fills (`orderId`/`fromId`/time/`cursor`/`limit`) with real trade ids, fees, timestamps and per-fill `realizedPnl` from the projected fill row (or replayed over retained engine fills without a projection URL). |
| GET | `/fapi/v1/income` | `REALIZED_PNL`/signed `COMMISSION` rows from user fills plus completed `TRANSFER` rows from the perp collateral bridge/projection (`incomeType`, `symbol`, time, `limit`, opaque cursor headers). |
| GET | `/fapi/v1/positionRisk` | Read-only isolated-position risk for `symbol`/`userId`: `positionAmt`, `entryPrice`, `markPrice`, `unRealizedProfit`, `liquidationPrice`, `isolatedMargin`, `marginAsset`, plus additive `maintenanceMargin`, `equity`, `health` and `adlRank` from the replicated perp risk view. |

The depth/trades/ticker routes are also the REST snapshot fallback after a public WebSocket
`resync`: clear the local book, fetch `/api/v3/depth` or `/fapi/v1/depth`, then apply
`depthUpdate` frames with the `lastUpdateId`/`U`/`u` rules. Options exposes the same fallback on
`/eapi/v1/depth` and `/eapi/v1/trades`; `/eapi/v1/historicalTrades` adds oldest-first fills with
`fromId`/`limit` filtering. With `PROJECTION_DATABASE_URL` unset, spot and perp trade-history
reads use the BFF's per-target cached retained engine fill window
(`trade_fill_events`/`history_order_refs`) instead of truncating at the last 5,000 log indices,
so retained older fills stay visible with stable timestamps alongside cursor pagination. With
the projection URL set, `spot_fills`/`perp_fills` serve the keyset-paginated history reads above.

For ledger-enforced targets, the routes use the same ledger-only path as `/api/v1/*`; the
dispatcher submits to the engine. `orderId` is the engine sequence, and `newClientOrderId` is the
idempotency key used by the engine and ledger. `newOrderRespType=ACK|RESULT|FULL` is supported
with `waitMs`/`wait_ms` capped at 2 s (`--order-wait-ms` remains the compatibility default when
the response type is omitted). An unresolved result after the wait returns `202` with an explicit
`PENDING_NEW`/`PENDING_CANCEL`/`PENDING_AMEND` status and the durable intent id — never
`REJECTED`. Order responses use the shared lifecycle (`PENDING_NEW`, `NEW`, `PARTIALLY_FILLED`,
`FILLED`, `PENDING_CANCEL`, `PENDING_AMEND`, `CANCELED`, `REJECTED`, `EXPIRED`). Retry with the
same `newClientOrderId`; query/cancel by `origClientOrderId` resolves the persisted ledger
mapping across replicas/restarts. `cummulativeQuoteQty` is derived from the limit price and
filled quantity; per-fill commissions are returned for `newOrderRespType=FULL`.

```sh
curl -s -X POST http://127.0.0.1:24300/api/v3/order \
  -d 'symbol=BTCUSDT&side=BUY&type=LIMIT&timeInForce=GTC&quantity=1&price=100&newClientOrderId=demo-1&userId=7'
curl -s 'http://127.0.0.1:24300/api/v3/order?symbol=BTCUSDT&origClientOrderId=demo-1&userId=7'
curl -s -X DELETE 'http://127.0.0.1:24300/api/v3/order?symbol=BTCUSDT&origClientOrderId=demo-1&userId=7'
```

### Options BFF and Binance `/eapi/v1` surface

An options target (`product: "options"`, `optionsLedgerAddr`, `optionsContract`, optional
`optionsPricerAddr`/`marketDataAddr`/`optionsUnderlying`) uses the same ledger-only path as spot and
perp: `PlaceOptionIntent`/`CancelOptionIntent`/`AmendOptionIntent` reserve premium or stress IM and
create the replicated outbox record; `options-dispatcher` performs the only engine write and
`options-ingestor` applies fills to the signed position. The BFF returns `202` with the durable
intent status URL; `waitMs`/`newOrderRespType=ACK|RESULT|FULL` (capped at 2 s) can wait for the
dispatcher bind, returns `PENDING_NEW`/`PENDING_CANCEL`/`PENDING_AMEND` while unresolved, and
`FULL` includes engine fill rows. Native cancel/amend accept `wait_ms` and return `200` when
settled or `202` with the explicit pending state when still unresolved; a rejected cancel/amend
returns `409` instead of leaving a stuck pending flag.

Option API symbols follow `UNDERLYING-YYMMDD-STRIKE-C|P` (for example `QQQ-261225-500-C`); the
lowercase engine/CR symbol (for example `qqq-400c`) is internal only. Both `/options/v1` and
`/eapi/v1` accept the canonical symbol and resolve it to the target contract. Native options routes
take `?symbol=QQQ-261225-500-C`; `target=` remains accepted for target files and operator scripts,
while every response and `status_url` carries the symbol.

Native reads and mutations:

| Method/path | Purpose |
|---|---|
| `GET /options/v1/contract` | Contract terms, API symbol, tick/lot/status/leverage. |
| `GET /options/v1/contracts` | Retained ledger contract metadata for historical order/exercise labels, including retired contracts absent from the live target catalog (`underlying=` required; `symbol=`/`target=` scopes one). |
| `GET /options/v1/chain` | Pricer chain page with mark/IV/Greeks; falls back to the replicated contract/mark. |
| `GET /options/v1/mark` | Mark, bid/ask IV, Greeks, stress IM/MM and price limits; the pre-existing ledger-only fallback also carries the risk checkpoint's underlying price/`underlyingTsMs` when no pricer is configured. |
| `POST /options/v1/orders` | Durable premium/IM intent; `202` + status URL. |
| `GET/DELETE /options/v1/orders/{id}` | Intent/engine-order projection and idempotent cancel. |
| `POST /options/v1/orders/{id}/amend` | Ledger-side amend and hold delta. |
| `GET /options/v1/orders` | Scoped user order history (`open=true` for open orders); `symbol`/`target`/`underlying`/`group`/`side`/`expiry_ts` filters intersect, `limit` is 1–512 and `before`/`cursor` page via `X-Options-Next-Before`/`X-Options-Has-More`. An `underlying=` query expands to every contract retained on that ledger for the underlying, including retired contracts whose target left the catalog. |
| `DELETE /options/v1/orders` | Scoped mass cancel over `symbol`/`target`/`underlying`/`group`/`side`/`expiry_ts` (at least one filter), returning `{cancelled,pending,errors}` per-order outcomes. |
| `POST /options/v1/orders/cancel/batch` | Explicit batch cancel of 1–128 unique `order_id`s with optional per-item/top-level `symbol`/`target` and `wait_ms` (cap 2 s); one ledger `SubmitBatch` + `WaitOrders` terminal wait per ledger, per-item `BatchOrderResult` outcomes in request order. |
| `POST /options/v1/orders/cancel-all` | Scoped mass cancel over the same query filters; `202` with the same outcome object. |
| `GET /options/v1/state` | One contract's account/position context (compatibility and focused reads). |
| `GET /options/v1/overview` | One ledger-wide account snapshot: account, positions, orders, transfers, settlements and aggregate risk. |
| `GET /options/v1/account`, `/positions` | Per-contract or underlying-wide (`?underlying=QQQ`) account/positions/margin reads without requiring a contract target; a target/symbol keeps the focused projection. |
| `GET /options/v1/margin`, `/margin/quote`, `/settlement` | Ledger risk reads and the exact stress-margin quote; `/margin/quote` rejects non-trading contracts before quoting. |

`GET /options/v1/state` returns the account and every user position plus the selected contract's
mark/risk/settlement. `GET /options/v1/overview` is the ledger-wide snapshot used by the terminal:
one read supplies account, all positions, orders, transfers, settlements and aggregate risk, and a
private-stream event refreshes it (250 ms debounce) with a 30 s reconciliation. The page does not
fan out one state call per contract target.

`POST /api/v1/wallet/transfer` is the unified wallet path. A ticket can carry `target` +
`direction` (legacy spot↔perp / spot↔options / spot↔delivery) or explicit `from`/`to` accounts
(`spot`, `perp`, `delivery`, `options`). It writes `BeginBridgeTransfer` with a deterministic
per-user/client transfer id and returns the durable `202` record(s); the standalone
`perp-bridge`/`delivery-bridge`/`options-bridge` workers perform the spot escrow legs. A
perp↔options ticket is two idempotent legs through spot: the BFF waits (bounded) for the source leg
to reach `complete`, then creates the destination leg. Delivery transfers route only through
spot; direct delivery↔perp/options routes are rejected so base and quote collateral cannot mix.
When the two derivative ledgers settle different quote assets the route is rejected with
`transfer_asset_mismatch`; a transfer cannot change assets, so use spot or convert first. The
terminal Wallet page shows spot, perpetual, delivery and options accounts, a from/to transfer form and one
merged history (`GET /api/v1/wallet/transfers` returns the perp, delivery and options histories); `/api/v1/assets`
returns the delivery/options ledger's collateral for that target. `/api/v1/private/assets?target=…&user_id=…`
is the same-origin balance push socket: the first frame is the `AssetsState` snapshot, later frames
are sent only when the balance changes, and the shared per-account poll backs off 1 s → 2 s → 4 s → 5 s
while idle with an immediate wake on match events. `/api/v1/private/events?target=…` is the
match-event socket backed by the same per-target `EventHub` as the desk stream: it starts at the
retained tail, drains burst pages by `next_after`, and resyncs when a reconnect cursor has fallen
out of retention. For the socket's `user_id`, normalized Binance `executionReport` (spot) or
`ORDER_TRADE_UPDATE` + `ACCOUNT_UPDATE` (perp) frames are sent before the raw page; the
`ACCOUNT_UPDATE` frame carries additive `mark`, `instrument_risk` and `account_risk` fields, and
a perp `AssetsState` carries the shared spot ledger balances in `spot_balances` for the bridge.
A page's distinct owner identities are resolved with bounded concurrency under one whole-page
deadline, and an empty target is evicted after a 30 s reconnect grace. Concurrent grid
detail/orders/fills/pnl/transfers reads coalesce their in-flight ledger/projection reads, and
orders/fills are scoped to the strategy's deterministic child order ids.
The terminal's initial user snapshot (assets, own open orders/stops with desk economics and the
perp/delivery account block) rides the connect `SNAPSHOT`; it patches open orders, account,
positions and risk from these frames and uses the scoped openOrders/`/api/v1/perp/account` REST
routes only for writes, errors and bounded reconciliation. `/api/v1/private/stream?target=…&user_id=…` multiplexes assets,
events and the normalized frames on one private desk socket; `/private/stream` and `/ws/<listenKey>`
are unified product aliases (target/product resolves options vs desk), and both stream protocols
are callable through either path. Spot/perp listen keys are created/kept alive/deleted on
`/api/v3/userDataStream` and `/fapi/v1/listenKey`; they share the options `ListenKeyStore`
(process-local only in single-replica/dev, fail-closed NATS JetStream KV in multi-replica) and
revocation hooks, so a key validates on any product's socket and `DELETE`/expiry publishes on
`<bucket>.revoked` so every pod sends `listenKeyExpired` and closes matching sockets. The desk
socket accepts a listen key or legacy `user_id`, sends a connect `SNAPSHOT` (with assets), and
keeps exact-once `after_log_index`/`after_ordinal` event backfill; normalized
`executionReport`/`ORDER_TRADE_UPDATE`/`ACCOUNT_UPDATE` frames carry `clientOrderId`, `intentId`,
`eventId` (plus `logIndex`/`ordinal`). The private normalizer waits briefly for the ledger's
bind/confirm entry to become visible (adaptive 250 µs→1 ms through the bind window, then
2/5/10 ms, up to ~28 ms; amended events
probe both the new and previous sequence) before falling back to a fresh engine-book owner read;
that book-only fallback leaves `clientOrderId`/`intentId` empty rather than fabricating `"0"`.
Spot grid pages opt into an additive `GRID_SNAPSHOT`/`GRID_UPDATE`/`GRID_ALERT` projection on the
same desk socket with `grid=1` (spot targets with a grid ledger only). `grid_limit` bounds cursor
replay and `afterSeq` is the grid cursor; one shared poll per `(target,user)` diffs the ledger
grid list on an adaptive 1–5 s cadence, is woken by `EventHub` pages, retains state for 30 s after
the last subscriber and keeps the most recent 512 frames. Too large a replay, a trimmed or
out-of-range cursor, or an expired watcher sends lowercase `resync` (`grid_gap`/`grid_trimmed`)
followed by a fresh snapshot. `GRID_UPDATE` replaces one grid on the list and carries its
`changes` tags and complete current alerts; the spot MVP alert kinds are `pending_action`,
`close_blocked`, `drain`, `failed`, `risk_exit` and `dormant`. `PATCH /api/v1/grids/{strategy_id}`
submits the revisioned TP/SL/range edit with `target`, `user_id` and `expected_revision`;
omitted fields stay unchanged and explicit `null` clears. Every spot voter must run the appended
ledger command before BFF replicas accept this route. The existing
`POST /api/v1/grids/{strategy_id}/reconcile` action rebuilds `working_children` and a cancelled
quantity floor from retained child orders, advances the deterministic child-slice allocator past
retained children, clears legacy dormant marks caused by managed pre-submit cancellations,
fences active grids whose total working children are below the non-dormant level count, completes
stopping drains, and clears a resolved child-missing pause/halt so the normal resume path can
place a fresh ladder. It never places orders itself.
The options stream adds `afterSeq`/`cursor` reconnect
replay over a bounded per-user ring (`seq`/`fid` dedupe; `RESYNC` + `SNAPSHOT` when the cursor is
out of range). Every desk and options private socket shares one limiter: the global ceiling
(default 8,192) is per replica as a safety valve, while the per-user ceiling (default 16) is
enforced across replicas through the NATS JetStream KV bucket `<listen-key-bucket>-sockets`
(`--nats-url`; each pod keeps a 30 s per-user lease renewed every 10 s and released on
disconnect, so a killed pod's count expires; without NATS or when the bucket is unavailable the
per-replica per-user cap still applies and `order_private_socket_shared_cap_degraded_total`
counts the fallback). `429` per-user, `503` global, `1013` slow-consumer close, `1012` on SIGTERM
drain. `GET /metrics` exposes shared-poll/event-hub/subscriber/rejection gauges plus `order_targets`,
`order_health_ready`, `order_draining`, `order_http_inflight_requests`,
`order_http_peak_inflight_requests`, `order_http_max_inflight_requests`,
`order_http_admitted_requests_total`, `order_http_shed_requests_total`,
`order_http_rejected_draining_total`, `order_private_socket_drain_total`,
`order_private_socket_shared_cap_backend{backend="nats"|"local"}`,
`order_private_socket_shared_cap_degraded_total`,
`order_private_grid_accounts`, `order_private_grid_subscribers`, `order_private_grid_polls_total`,
`order_private_grid_frames_total`,
`order_listen_key_backend{backend="nats"|"local"}`, `order_listen_key_errors_total`,
`order_rate_limit_backend{backend="nats"|"local"}`, `order_rate_limit_degraded_total`,
`order_latency_nanoseconds{hop,quantile}`, `order_latency_max_nanoseconds{hop}` and
`order_latency_count_total{hop}` (BFF total/engine-write/ledger/outbox hops). `GET /latency/status`
returns the full per-hop fixed-bucket snapshot for interval diffs; these are process-local
`Instant` durations, not cross-host clock measurements. The terminal keeps `/api/v1/assets`
plus `/api/v1/events` as fallbacks. The options add-margin panel and Transactions tab continue
to use the same transfer record; the read is the `transfers` list in `GET /options/v1/state`.

The Binance-compatible `/eapi/v1` surface covers the common options client:

- public: `ping`, `time`, `exchangeInfo`, `depth`, `trades`, `historicalTrades`, `klines`,
  `mark`, `ticker`, `index`, `openInterest`, `exerciseHistory`;
- private: `marginAccount`/`account`, `position`, `order` (POST/DELETE/GET), `openOrders`,
  `historyOrders` (cursor/time/ID/fromId paging), `userTrades` (real replicated fill records and
  cursor/fromId/time/order filters), `batchOrders` (POST/DELETE; up to 100 orders),
  `allOpenOrders` (symbol-scoped per-order outcomes), `allOpenOrdersByUnderlying`
  (underlying-scoped per-order outcomes), `commission`, `exerciseRecord` (ledger-wide settlements
  with real settlement timestamp/seq and filters), `bill` (ledger-wide deduped transfers with
  currency/recordId/time/cursor filters), `listenKey` (POST/PUT/DELETE).

Private routes require `X-MBX-APIKEY` plus HMAC-SHA256 `timestamp`/`recvWindow`/`signature`;
`--options-api-allow-user-id` is the explicit demo fallback. `depth`/`trades`/`historicalTrades`/
`ticker` are projected from the engine's replicated book and event window; `klines` delegates to
`market_data_system` when `marketDataAddr` is set (a missing service returns a typed `-1006`);
`mark`/`index` use `options-pricer` when configured and `mark` falls back to the replicated ledger
mark. The private `/private/stream` user-data WebSocket is implemented through the options
ledger's `StreamUserEvents`/`GetUserOverview` feed, the BFF `OptionsWsHub` and the native
`/options/v1/private/listen-key` routes (`POST`/`PUT`/`DELETE`); `/eapi/v1/listenKey` shares the
same store. The store uses a NATS JetStream KV bucket when `--nats-url` is set (shared across
replicas, 60-minute max age, one `<bucket>.revoked` subscription per process fanning out to both
desk and options revocation hooks). Keepalive refreshes both the key entry and its `user-<id>`
index in that bucket, and expiry/deletion only clears the index when it still points at the
expiring key, so a stale socket cannot orphan a newer key. A configured NATS backend never falls
back to process-local key operations: a failed KV call returns typed `503`/`Retry-After`
(`listen_key_store_unavailable`) and does not mint a key. The process-local map is used only when
no NATS backend is configured (single-replica/dev); multi-replica systems require the shared
bucket and render `--require-shared-listen-keys`. The hub emits order/account/position, aggregate
`GREEK_UPDATE` and transition-only `RISK_LEVEL_CHANGE` events. The public `/market`/`/public` aliases,
mark/index/lifecycle/ticker/OI streams live in the market-data service. The full
contract, schemas, errors, rate limits and deviations are in
[`docs/options/OPTIONS_BINANCE_API.md`](../docs/options/OPTIONS_BINANCE_API.md).

### Unified REST rate limits

One per-identity limiter backs the Binance-shaped REST surfaces (`/api/v3/*`, `/fapi/v1/*`,
`/eapi/v1/*` and public market-data REST). The identity is the mapped API-key user (or hashed API
key when unsigned) or demo `userId`; spot, perp and options traffic for one identity accumulates
into the same bucket. Defaults: 2,400 request weight/minute, 300 orders/10 seconds and 1,200
orders/minute (`--options-api-max-weight` configures the weight budget). Every response
carries `X-MBX-USED-WEIGHT-1M`, `X-MBX-ORDER-COUNT-10S` and `X-MBX-ORDER-COUNT-1M`. Exceeding a
limit returns the shared error envelope with `429` (`-1003` weight or `-1015` order count),
`Retry-After: 1` and `retryAfterMs: 1000`; a repeated over-limit request while still over budget
escalates to `418` with the same envelope/headers. `GET /api/v3/rateLimit/order` and
`GET /fapi/v1/rateLimit/order` return the current 10-second and 1-minute `ORDERS` rows
(`rateLimitType`, `interval`, `intervalNum`, `limit`, `count`). Order counts cover order-mutating
requests (single order POST/DELETE/cancelReplace and all-open/batch cancel routes); the counter is
request-based and does not decrement on fills.

With `--nats-url`, the fixed-window counters live in the shared NATS JetStream KV bucket
`<listen-key-bucket>-ratelimit` (120 s max age, CAS updates, hashed identity keys), so a user's
combined traffic across every replica hits one limit and the response headers agree on every pod.
Without NATS the limiter is process-local (single-replica/dev). If the shared bucket is
unavailable, each replica enforces the same limits as a local safety cap, increments
`order_rate_limit_degraded_total`, and reports the active backend in
`order_rate_limit_backend{backend="nats"|"local"}`; it never fails open.

## 🛡️ Safety

- The engine and demo listeners are plaintext and unauthenticated; run them on loopback or a
  trusted private network behind a gateway.
- Demo writes require an `X-Demo-Action` header (the UI sends `submit`); it is a CSRF-style
  guard, not authentication.
- Orders are real replicated writes. The engine holds no balances, accounts or freeze state; it
  reports fill fees, and the desk's freeze/settlement figures are clearly labelled estimates. Reset
  a demo by restarting the engine with a fresh `--data-dir`.

## ✅ Checks

```shell
cargo test --manifest-path order_system/Cargo.toml
cargo clippy --manifest-path order_system/Cargo.toml --all-targets -- -D warnings
cargo fmt --manifest-path order_system/Cargo.toml -- --check
./scripts/bff-market-data-conformance.sh
```

The focused interface conformance matrix, its exact test names and the evidence
for review checks 1–10 (durable client IDs across restart/replica, scoped mass
cancel, underlying positions, fast-WS/gap recovery, real fill fields, REST-vs-WS
depth, shared errors/cutoff and listen-key expiry) are in
[`docs/BFF_MARKET_DATA_CONFORMANCE.md`](../docs/BFF_MARKET_DATA_CONFORMANCE.md).
