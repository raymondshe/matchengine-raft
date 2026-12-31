# Public REST functional test enhancement plan

Status (2026-12-29): Track A Phases 0–3 are implemented as a Rust harness + 46
directory-discovered cases in [`tests/api/`](../tests/api/README.md) against the OrbStack lab
(`http://127.0.0.1:8080`, fixed user `1000`; see also [`TESTING.md`](./TESTING.md)): foundation
`API-CON-01`–`07`, smoke `API-SMOKE-01`, spot `API-SPT-01`–`11`, perpetual `API-PER-01`–`08`,
delivery `API-DLV-01`–`07`, options `API-OPT-01`–`08` and cross-product `API-X-01`–`04`. The
143-route manifest reports 125 implemented, 12 planned (`/api/v1/grids*`), 6 explicit exclusions
and 0 unowned routes. Fixture or lifecycle gaps that the shared quickstart lab cannot exercise
without destructive clock/mark or worker-restart control are pinned explicitly in tests and
`routes.json.known_gaps` (43 gaps).
Track B semantic/recovery assurance (#68b) is implemented below; it is independent of the REST
contract evidence and neither suite alone is exchange certification or proof of consensus
correctness.

Inputs:

- [`reports/exchange_core_standard_test_cases_report.md`](../reports/exchange_core_standard_test_cases_report.md)
  — assurance gap analysis and the broader semantic/recovery test backlog.
- [`docs/API_REFERENCE.md`](./API_REFERENCE.md) — current product REST contract and
  documented compatibility gaps.
- [`docs/ORDER_TYPES_V11.md`](./ORDER_TYPES_V11.md) — engine order-shape semantics.
- [`docs/TESTING.md`](./TESTING.md) — existing engine, ledger and crate test coverage.

## 1. Priority decision

The report is correct that public API tests alone cannot certify matching determinism, ledger
conservation, or Raft recovery. However, the immediate requirement is different: **build a
black-box functional test suite that drives every supported product, order type and position
activity through the public REST API first.**

The work therefore runs as two explicit tracks:

| Track | Priority | Scope | Purpose |
|---|---|---|---|
| **A — Public REST functional suite** | **P0, first delivery** | HTTP requests and responses through the BFF: `/api/v1`, `/api/v3`, `/fapi/v1`, `/delivery/v1`, `/options/v1`, `/eapi/v1` | Prove that a client can discover, trade, query, modify, close, settle and reconcile every product through its advertised REST contract |
| **B — Semantic and recovery assurance** | P1, parallel/after Track A | Golden matching, property/differential tests, ledger invariants, snapshot/restart, Raft fault injection, idempotent outbox, settlement-source faults | Prove the internal economic and durability claims that HTTP tests cannot establish |

Track A is not a substitute for Track B. Passing REST tests must never be described as exchange
certification or as proof of consensus correctness.

### Definition of done for Track A

1. Every public REST route in the current contract has an owned test in a checked-in coverage
   manifest, or an explicit documented exclusion with a reason.
2. Every product supports positive and negative tests for all order shapes exposed on its public
   surfaces, including lifecycle outcomes, not just `202` acceptance.
3. Every position activity — open, add, reduce, close, transfer, funding, liquidation, expiry and
   option settlement/exercise where applicable — is asserted through user-scoped REST reads and
   exact decimal accounting.
4. Native and compatibility surfaces that claim the same state agree after every lifecycle step.
5. `202` intents, retries, duplicate cancels, batch partial failures and restart/retry paths are
   tested with explicit terminal-state waits; timeouts are never asserted as rejections.
6. The suite runs against a deterministic isolated stack with no live marks, external networks,
   real market hours, wall-clock expiry waits or shared users.

## 2. Scope and ground rules

### 2.1 Public surfaces in scope

| Product | Discovery | Order entry / mutation | Account, position and history reads | Public market/reference reads used as fixtures |
|---|---|---|---|---|
| **Spot** | `GET /api/v3/exchangeInfo`, `GET /api/v1/backends` | `/api/v1/orders`, `/orders/batch`, `/orders/cancel`, `/orders/cancel/batch`, `/orders/amend`; `/api/v3/order`, `/order/cancelReplace`, `DELETE /order`, `DELETE /openOrders` | `/api/v1/assets`, `/orders/{intent_id}`, `/wallet/transfers`; `/api/v3/order`, `/openOrders`, `/allOrders`, `/myTrades`, `/account`, `/rateLimit/order` | `/api/v3/depth`, `/trades`, `/historicalTrades`, `/aggTrades`, `/ticker/*`, `/book` |
| **Perpetual** | `GET /fapi/v1/exchangeInfo`, `GET /api/v1/backends` | `/api/v1/orders`, batch/cancel/amend; `/api/v1/perp/conditional`, cancel; `/fapi/v1/order`, `/fapi/v1/allOpenOrders` | `/api/v1/perp/account`, `/positions`, `/conditionals`; `/fapi/v1/openOrders`, `/allOrders`, `/userTrades`, `/income`, `/positionRisk`; `/api/v1/wallet/transfers` | `/fapi/v1/premiumIndex`, `/fundingRate`, `/openInterest`, mark/index feeds |
| **Delivery** | `GET /delivery/v1/contracts` (current + next quarter), shared `/api/v1/backends` | Shared `/api/v1/orders`, batch/cancel/amend, `/api/v1/perp/conditional` and cancel | `/delivery/v1/positions`, `/account`, `/orders`, `/settlements`; shared `/api/v1/perp/account`, `/positions`, `/assets`; `/api/v1/wallet/transfers` | `/delivery/v1/mark/{symbol}`, index/settlement endpoints |
| **Options** | `GET /eapi/v1/exchangeInfo`, `/options/v1/contract`, `/options/v1/contracts`, chain | `/options/v1/orders`, batch, cancel, cancel batch, cancel-all, amend; `/eapi/v1/order`, `/batchOrders`, mass cancels | `/options/v1/overview`, `/state`, `/account`, `/positions`, `/margin`, `/orders`, `/settlement`; `/eapi/v1/marginAccount`, `/account`, `/position`, `/order`, `/openOrders`, `/historyOrders`, `/userTrades`, `/exerciseRecord`, `/bill`, `/commission` | `/options/v1/mark`, `/options/v1/chain`, `/eapi/v1/depth`, `/trades`, `/mark`, `/ticker`, `/exerciseHistory` |

Out of scope for Track A assertions:

- Internal/legacy routes, engine `/write`/`/read`, ledger gRPC, operator console, manager and
  control-plane admin APIs. These may be used only for **fixture setup**
  (seeding users, setting marks/clocks, forcing expiry). No assertion may depend on them.
- WebSocket streams as the sole oracle. Private/public WS behavior belongs to a follow-up stream
  contract suite; REST tests may poll their REST equivalents and verify REST snapshot/read-back.
- FIX/SBE and venue compatibility claims.

### 2.2 Authentication and API shape

- Native `/api/v1/*` mutations currently require `X-Demo-Action: submit`; `/api/v3/*` is an
  unsigned adapter selected by `userId`; `/eapi/v1/*` private routes require
  `X-MBX-APIKEY` plus an HMAC `timestamp`/`recvWindow`/`signature`. Tests must cover the documented
  auth matrix for each surface, including missing/invalid credentials and missing action headers.
- All assertions use the shared error envelope (`code`, `msg`, `kind`, `retryable`,
  `retryAfterMs`, `data`), including the native wrapper alias, and verify that rejected requests
  create no order, hold, position or ledger mutation.
- Tests use canonical public symbols and must reject/never assert on leaked internal target IDs,
  engine addresses, ledger shards or node internals in public responses.

### 2.3 Determinism and data

- Use only exact decimal strings and an independent `Decimal`-based oracle; never convert prices,
  quantities, fees, margin, PnL or balances through binary floating point.
- Every case gets a unique `user_id`, unique `client_order_id`/`client_transfer_id`, and a known
  initial balance. Shared users and shared market-moving orders are forbidden.
- Run against a deterministic lab profile with open market hours disabled (except explicit
  market-hours tests), controllable marks/indices, known tick/lot/fees/leverage, and a
  controllable lifecycle clock for GTD/Day expiry, funding, delivery expiry and option expiry.
- Test-only fixture controls may seed accounts, set marks and advance the clock through a harness
  sidecar or existing worker/CLI hooks. The operations under test and all assertions use public
  REST. Cases must not depend on Yahoo/Binance live quotes or real calendar dates.
- Every case records the stack image digest, test profile, seed, fixed timestamps and captured
  request/response IDs; failures include the last observed order, position, balance and error body.

## 3. Gaps to close before the suite can claim full coverage

These are findings from reconciling the report with the current API contract; resolve or record
each in the route coverage manifest.

| Gap | Current observation | Plan action |
|---|---|---|
| Existing smoke covers only a small happy path | `scripts/local-stack-smoke.py` calls `/api/v1/*` and exercises only a small spot/perp happy path | Keep it as a stack liveness check; build the new Track A suite strictly against public REST |
| Native v11 order shapes are not reconciled with the REST ticket | `docs/API_REFERENCE.md` mentions schema-v11 stop/market-to-limit/trailing/peg variants, while `PlaceTicket` exposes `type` (`Limit`/`Market`) plus `tif`, `post_only`, `stop_price`, `display_volume`; MTL/trailing/peg are engine-level | Freeze the public allowlist in `API-CON-01`; either expose and test the missing fields or correct the docs and add explicit unsupported/rejection tests. Do not count engine-only coverage as REST coverage |
| Delivery design prose includes routes not present in V1 | `DELIVERY_FUTURES_DESIGN.md` lists future `/delivery/v1/order*` routes, while current V1 writes use shared `/api/v1/orders` and `/delivery/v1` is read-only | Test the currently implemented contract in `API_REFERENCE.md`; mark deferred `/dapi` and future routes as out of scope |
| Lifecycle timing needs deterministic control | Funding, liquidation, delivery expiry/settlement and option expiry cannot be tested reliably by waiting on wall-clock time or live marks | Add/confirm a test-only clock, mark/index and settlement-source fixture control before Phase 3 |
| Some risk outcomes lack a dedicated public read route | Perp `forceOrders` is absent; funding/liquidation/ADL may only be observable through `account`/`positions`/`userTrades`/`income` and mark changes | Define the minimum public-REST assertions through existing reads; if an outcome is not observable, add an API read model or record it as a documented contract gap |
| Compatibility surfaces have documented holes | `/api/v3` rejects `TAKE_PROFIT*`; perp has no `/fapi` order types for stops/TP/SL (mark conditionals are native); options `MARKET`/`GTX`/`reduceOnly`/leverage are extensions | Treat documented gaps as negative contract tests, and require native and compatibility surfaces to agree wherever both claim support |
| No route-level coverage manifest | There is no single inventory mapping every documented public route to executable cases | Add a checked-in manifest and a CI check that fails when a documented route has no test or exclusion |

## 4. Harness design

### 4.1 Proposed layout

```text
tests/api/
  README.md                 # how to run against local/OrbStack/CI fixture stack
  harness/
    client.py               # HTTP client, auth modes, shared error envelope, retries
    stack.py                # deterministic fixture setup + clock/mark controls
    oracle.py               # exact Decimal accounting and expected-state helpers
    assertions.py           # order/position/balance/cross-route invariants
  cases/
    foundation/ spot/ perp/ delivery/ options/ cross_product/
  manifests/
    routes.json             # documented route -> test IDs or exclusion reason
    profiles.json           # users, balances, symbols, fees, mark trajectories
  run.py                    # filters, parallel lanes, JUnit/JSON report
```

A Python 3 standard-library runner matches the existing `scripts/*.py` tooling and avoids adding
a test framework dependency. If typed client generation is preferred, the same manifest and case
IDs should remain the source of truth.

### 4.2 Core helpers

- `submit_and_wait()`: place an order, preserve `intent_id`/`status_url`/`client_order_id`,
  poll `GET` status until terminal or explicitly open, and distinguish `202` pending from
  rejection or timeout.
- `wait_for_read_back()`: poll revision/sequence-sensitive reads until the expected state is
  visible; bounded timeouts fail with the last public response, never with a sleep assumption.
- `expected_balances()` / `expected_position()`: independent exact-decimal model for holds,
  maker/taker fees, realized PnL, transfers, funding, settlement and position entry price.
- `assert_cross_route_state()`: compare native/compatibility/account/position/history reads for
  the same user and symbol after every mutation.
- `assert_error_and_no_mutation()`: verify HTTP status, error envelope/code/reason, and unchanged
  balances, open orders, positions and history before/after a rejected request.

### 4.3 Fixture stack profile

Use the quickstart product mix under controlled data: spot `GBPUSD` and `SPYIUSD` (with and
without market hours), perp `BTCUSDT-PERP`, delivery current + next quarter `BTCUSD_*`/`ETHUSD_*`,
and an options chain with ITM/ATM/OTM calls and puts and a near-expiry contract. Seed at least two
trading users plus a maker user per book, and a user with insufficient balances. Pin fees,
leverage caps, tick/lot/min-notional, mark trajectories and settlement sources in the profile.

### 4.4 Execution lanes and artifacts

- **Per-test isolation:** unique user IDs and IDs per case; tests that move marks or trigger
  lifecycle transitions run in a dedicated serial lane or on a fresh stack.
- **Artifacts:** JSON/JUnit report, per-case request/response log with redacted secrets, exact
  image digests, fixture seed and clock/mark event log.
- **CI staging:** first run locally/OrbStack against the deterministic stack; add a dedicated CI
  contract+functional job once stable. Required release gate: full matrix green on the fixture
  stack. Keep live quickstart smoke separate and non-deterministic.

## 5. Test case catalogue

Each case includes: fixture setup, public request(s), expected HTTP status/envelope, state delta
observed through public reads, invariant checks, and cleanup. IDs below are the initial manifest
keys; variants can be parameterized but must remain individually discoverable.

### 5.1 Foundation and cross-surface contract

| ID | Case | Primary assertions |
|---|---|---|
| `API-CON-01` | Contract inventory and discovery | Capture every documented public route and its allowlisted parameters/order types per product; assert discovery payloads (`exchangeInfo`, `/delivery/v1/contracts`, `/options/v1/contract`, `/api/v1/backends`) agree on symbols, precision, fees, leverage, lifecycle and pricing; no internal topology leaks |
| `API-CON-02` | Precision, filter and parameter validation | Tick/lot/min-notional boundaries, malformed/negative/zero decimals, unsupported combinations, wrong target/product, oversized bodies/IDs, unknown query parameters; assert shared error envelope and zero holds/orders/positions created |
| `API-CON-03` | Idempotency and retries | Same `client_order_id` + same payload returns the same order/intent and one economic effect; same key + changed payload rejects; duplicate cancel/amend; duplicate batch keys; retry after timeout/restart; spot retention-window behavior documented and tested before pruning |
| `API-CON-04` | Pagination, filters and bounds | `openOrders`/`allOrders`/history/trades/income/bills/settlements across pages: no gaps/duplicates, stable newest-first ordering, cursor round-trip, filter intersections, exact bounds for `limit`/`fromId`/time/orderId |
| `API-CON-05` | Auth, action header and rate limits | Native missing `X-Demo-Action`, invalid/expired options HMAC, wrong API key/user, unsupported Binance routes, request-weight/order-count 429 and repeat 418 with `Retry-After`, `Retry-After`/shared envelope, headers on every response |
| `API-CON-06` | Cross-route consistency | After each order/position transition, native and compatibility reads plus account/positions/orders/trades agree on status, quantity, price, fees, IDs and timestamps; no cross-user or cross-product leakage |
| `API-CON-07` | Intent status and ambiguous outcome handling | `202` status URL polling, timeout is not `REJECTED`, original intent remains queryable, cancel/amend during pending states converges, restart/retry does not duplicate effects |

### 5.2 Spot

| ID | Case | Primary assertions |
|---|---|---|
| `API-SPT-01` | Limit GTC maker/taker lifecycle | Rest, partial/multiple fills, FIFO at a level, amend price/volume, cancel remainder; balances/holds move exactly; `openOrders`/`allOrders`/`myTrades` agree; maker/taker fees use configured fee asset |
| `API-SPT-02` | TIF matrix and expiry | IOC partial/full/no-fill cancel; FOK all-or-none and FOK preflight; GTD and Day expire at controlled clock; GTC survives; released holds exact; expired orders terminal and non-cancellable |
| `API-SPT-03` | Market orders | Base-volume and quote-volume (`quoteOrderQty`) sweeps; partial liquidity/no liquidity; exact quote spend/commission; cash/market conversion and no rest |
| `API-SPT-04` | Post-only / `LIMIT_MAKER` | Rests when non-crossing; crossing attempt rejects with no fill; amend crossing rejected; cancel/release works |
| `API-SPT-05` | Stop orders | Stop-market and stop-limit park before trigger, trigger on last trade, child limit may rest or cancel remainder per engine contract, cancel-before-trigger; invalid/unsupported `TAKE_PROFIT*` rejected with no hold |
| `API-SPT-06` | Iceberg | Visible tranche versus hidden quantity, replenishment on fills, priority reset, cancel and amend; validation of `display_volume`/`icebergQty` bounds |
| `API-SPT-07` | Cancel/amend/batch/cancelReplace | Single/batch place up to limits, per-item validation, batch cancel, mass cancel symbol scope, amend pending/terminal errors, `cancelReplace` both `STOP_ON_FAILURE` and `ALLOW_FAILURE` success/failure paths; no partial unintended effects |
| `API-SPT-08` | Self-trade prevention / owner identity | Where exposed through REST, verify STP modes (resting/aggressor/both/off) and FOK preflight; if only engine-level, record as a Track A gap |
| `API-SPT-09` | Market hours and target phase | Closed session rejects new placement/amend/freeze with `target_closed`, allows cancel; `exchangeInfo` reports `CLOSED`/phase and next open/close; open boundary accepts; ledger close-only gate overlays phase and rejects new risk |
| `API-SPT-10` | Wallet/escrow transfers | Spot→perp/delivery/options deposit and withdrawal, insufficient balance, duplicate `client_transfer_id`, history states; ledger balances and transfer rows reconcile |
| `API-SPT-11` | Spot reconciliation and conservation | Per user, sum free+locked for each asset equals initial balance plus fills/fees/transfers; open-order holds match all resting orders; no negative free balance under accepted operations |

### 5.3 Perpetual

| ID | Case | Primary assertions |
|---|---|---|
| `API-PER-01` | Limit and market order lifecycle | Maker/taker rest/cross/partial/full/cancel/amend; base-volume enforcement; GTC/IOC/FOK/post-only where supported; quote-volume/iceberg/stop rejected with stable errors and no hold |
| `API-PER-02` | Position lifecycle | Open long and short, increase, partial reduce, full close, non-reduce-only flip, reduce-only flip rejection; position size/entry/margin/liquidation price/uPnL/health and `positionRisk` read-back remain consistent |
| `API-PER-03` | Margin, leverage and fees | Leverage cap and zero/non-integer leverage rejection; initial margin and fee holds; realized PnL/fee rows in `userTrades`/`income`; spot↔perp transfer bridge idempotency and withdrawal failure paths |
| `API-PER-04` | Mark-trigger TP/SL conditionals | Limit and market-at-trigger conditionals, trigger on replicated mark not last trade, reduce-only reservation, cancel before/after trigger, stale/unhealthy/out-of-band mark rejection, sibling reduce-only volume cannot over-close |
| `API-PER-05` | Mark, price-band and risk gates | Set mark to move outside band; new risk-increasing order rejects and resting risk-increasing orders are swept/cancelled while reduce-only orders remain; stale/unhealthy mark blocks new risk and recovers on fresh mark |
| `API-PER-06` | Funding lifecycle | Controlled funding boundary/funding rate: positive and negative funding, partial sweep chunks, exactly-once per account/interval, account/position/income changes, insurance shortfall/socialized path, no duplicate after retry/restart |
| `API-PER-07` | Liquidation and ADL/insurance | Controlled mark crosses liquidation price: partial then full liquidation, liquidation order and fee accounting, insurance surplus/deficit, ADL ranking/clawback, user cannot over-close or flip; assert via account/position/trades/income/positionRisk or document any missing read route |
| `API-PER-08` | Perp cancel/amend/mass/batch | Amend hold delta, failed amend restores terms, cancel by order/client ID, all-open cancel symbol scope, batch placement partial failure, no cross-symbol/users effects |

### 5.4 Delivery futures

| ID | Case | Primary assertions |
|---|---|---|
| `API-DLV-01` | Contract discovery and lifecycle metadata | Current + next quarter contracts, dated symbols and `BTCUSD_QUARTER` alias resolution, inverse multiplier/margin asset/fees, settlement/cutoff/expiry timestamps, status, mark route; funding/basis fields zero; no funding endpoints or accrual |
| `API-DLV-02` | Inverse limit/market lifecycle | Base coin collateral, contract quantity conventions (integer contracts), limit/market GTC/IOC/FOK and reduce-only, maker/taker fee accounting, position/account reads and shared `/api/v1/perp/account` consistency; unsupported stop/trailing/peg/iceberg/quote-volume rejected before hold |
| `API-DLV-03` | Conditional orders | Mark-trigger limit/market TP/SL, reduce-only reservation, cancellation, listing/cancel status, mark health/band gates; no funding behavior |
| `API-DLV-04` | Position lifecycle | Open/add/reduce/close/flip/reduce-only rejection with inverse entry, margin and PnL; isolated risk, liquidation price, fees in base coin; position and order history filter/pagination |
| `API-DLV-05` | Close-only and expiry halt | Controlled clock enters close-only: new non-reduce-only rejected, reduce-only allowed with fee-only hold, cancels allowed; enters expiry halt: working orders cancelled/expired, no new risk, status visible in contracts/account/orders |
| `API-DLV-06` | Settlement and no double settlement | Settle open long/short at controlled index mean, exercise fee/insurance/shortfall accounting, `/delivery/v1/settlements` records immutable and per-user history queryable after delisting, positions flat/account released, repeat settle/retry does not duplicate payout |
| `API-DLV-07` | Spot↔delivery bridge and cancellation | Transfer collateral in/out with duplicate IDs, insufficient collateral, bridge-down failure; cancel/amend across statuses; shared routes and `/delivery/v1` read agreement |

### 5.5 Options

| ID | Case | Primary assertions |
|---|---|---|
| `API-OPT-01` | Contract, chain and quote metadata | Canonical uppercase option symbols, call/put terms, multiplier 100, tick/step, expiry/cutoff/settlement, mark/IV/Greeks/stress margin, `/options/v1/margin/quote` parity with placement hold; contract status gates quote |
| `API-OPT-02` | Limit order lifecycle and TIF | LIMIT GTC/IOC/FOK/GTX (`postOnly`) via native and `/eapi/v1`; buy premium+ fee hold versus sell stress-IM hold; rest/cross/partial/full/amend/cancel; maker/taker/settlement fees; reduce-only and batch/mass-cancel behavior |
| `API-OPT-03` | Market extension and margin extensions | `MARKET` IOC-style extension; `leverage`/`marginMode` bounds, `maxInitialMargin`, `expectedRiskEpoch` within/outside tolerance, stale risk rejection, insufficient collateral, liability/risk read-back |
| `API-OPT-04` | Self-trade prevention | `NONE`, `EXPIRE_TAKER`, `EXPIRE_MAKER`, `EXPIRE_BOTH` via `selfTradePreventionMode`; maker/taker cancellation outcomes and position/account unchanged as specified |
| `API-OPT-05` | Position lifecycle and account views | Long/short open/add/reduce/close, signed position and average/premium/fees/realized PnL; `/options/v1/account`, `/positions`, `/overview`, `/state`, `/eapi/v1/position`, `/marginAccount`, `/userTrades` agree; underlying-wide aggregation and symbol filtering |
| `API-OPT-06` | Expiry, exercise and cash settlement | Controlled expiry for ITM long/short, ATM and OTM call/put: automatic European exercise, intrinsic payoff boundaries, premium already paid versus settlement cash flow, fees/insurance/shortfall, `exerciseRecord`/`settlement`/`bill`; no early exercise; repeated trigger/retry is idempotent and single-pay |
| `API-OPT-07` | Close-only, reduce-only and lifecycle gates | Close-only/reduce-only acceptance, non-reduce-only rejection before premium/IM hold, cancel allowed, stale last-trade cutoff, settled/retired contract history remains queryable, chain/metadata phase agrees |
| `API-OPT-08` | Batch, mass cancel and listen-key REST lifecycle | Batch place/cancel partial failures and request order, scoped cancel-all filters never touch another contract/user, listen key create/keepalive/delete invalidation observed through REST auth; no duplicate intents |

### 5.6 Cross-product state, failure and accounting

| ID | Case | Primary assertions |
|---|---|---|
| `API-X-01` | Cross-product isolation | Wrong target/symbol on each route is rejected; spot/perp/delivery/options balances, positions and histories never cross-contaminate; option underlying aggregation only includes matching contracts |
| `API-X-02` | Read-after-restart continuity | Restart BFF/dispatcher/ledger workers between pending, open, partial, terminal and settlement states; status URLs, order history, idempotency keys, positions, balances, transfers and settlement records remain consistent and no effect duplicates |
| `API-X-03` | Fee, PnL and conservation invariants | For every accepted fill/settlement/transfer/funding/expire event, exact Decimal deltas reconcile across user balances, holds, positions, fees, insurance/pool or settlement records; no undocumented negative available balance |
| `API-X-04` | Large/parallel request behavior | Concurrent duplicate client keys, simultaneous cancel/amend, batch races and near-rate-limit bursts preserve single-effect semantics and deterministic terminal read-back |

## 6. Coverage matrices

### 6.1 All public order types/shapes to pin and test

| Surface | Order types / shapes | Required cases |
|---|---|---|
| Spot native `/api/v1` | `Limit`, `Market`; TIF `GTC`/`IOC`/`FOK`/`GTD`/`Day`; `post_only`; parked stop via `stop_price`; `display_volume` iceberg; quote/base volume | `API-SPT-01`–`07`; `API-CON-01` pins exact allowlist |
| Spot compatibility `/api/v3` | `LIMIT`, `MARKET`, `STOP_LOSS`, `STOP_LOSS_LIMIT`, `LIMIT_MAKER`; `quoteOrderQty`, `icebergQty`; `cancelReplace` | `API-SPT-02`–`07`, `API-CON-01` |
| Perpetual native `/api/v1` | `Limit`, `Market`; TIF matrix and supported `post_only`; `reduce_only`; ledger mark-trigger conditionals (`take_profit`/`stop_loss`, `Limit`/`Market`); unsupported stop/iceberg/quote-volume negative cases | `API-PER-01`–`08`, `API-CON-02` |
| Delivery native shared `/api/v1` | `Limit`, `Market`; TIF matrix; `reduce_only`; mark-trigger conditionals; unsupported stop/iceberg/quote-volume negative cases | `API-DLV-02`–`07`, `API-CON-02` |
| Options native `/options/v1` and `/eapi/v1` | `LIMIT` with `GTC`/`IOC`/`FOK`/`GTX` (`postOnly`), `MARKET` extension; `reduceOnly`; `leverage`/`marginMode`/`expectedRiskEpoch`; STP modes; batch/mass cancel; amend | `API-OPT-02`–`08`, `API-CON-01` |
| Engine schema v11 shapes not on REST `PlaceTicket` | Market-to-limit, trailing stop, pegged, STP owner identity | Explicit decision in `API-CON-01`: expose through public REST and add positive cases, or document as engine-only and keep negative/no-claim tests. Currently not covered as public REST types |

### 6.2 Position activities

| Activity | Spot | Perpetual | Delivery | Options | Mandatory assertions |
|---|---|---|---|---|---|
| Open / add | `API-SPT-01` | `API-PER-02` | `API-DLV-04` | `API-OPT-05` | Position/inventory, entry/avg price, hold/margin, fees, history rows |
| Partial reduce / full close | `API-SPT-01`, `API-SPT-03` | `API-PER-02` | `API-DLV-04` | `API-OPT-05` | Realized PnL, freed margin/hold, zero position, trade/income rows |
| Flip / invalid reduce | `API-CON-02` | `API-PER-02` | `API-DLV-04` | `API-OPT-06` | Non-reduce flip allowed where specified; reduce-only cannot flip/open; no partial state |
| Transfer collateral | `API-SPT-10` | `API-PER-03`, `API-X-03` | `API-DLV-07` | `API-OPT-05`, `API-SPT-10` | Source/destination balances, idempotent transfer history, insufficient/bridge errors |
| Funding | — | `API-PER-06` | — (negative no-funding test) | — | Exactly-once account/position delta, positive/negative, insurance/shortfall |
| Liquidation / ADL | — | `API-PER-07` | `API-DLV-04` (risk/liquidation price read) | `API-OPT-07` (stress margin gate) | Liquidation trigger, fee/waterfall, remaining position, no user over-close |
| Expiry / settlement | Market hours only | — | `API-DLV-06` | `API-OPT-06` | Close-only/halt, final settlement price, cash/position release, immutable records, idempotency |
| Exercise / assignment | — | — | — | `API-OPT-06` | ITM/ATM/OTM boundaries, call/put, long/short, premium vs intrinsic, exercise records |
| Fees / PnL / reconciliation | `API-SPT-11` | `API-X-03` | `API-DLV-06` | `API-OPT-05` | Exact decimal conservation across all balances/positions/income/bills |

### 6.3 Per-endpoint minimum

For every endpoint in the route manifest, unless explicitly excluded, require:

1. success response with schema and state delta;
2. validation/error envelope and no-mutation check;
3. auth/action-header check on mutating or private routes;
4. not-found/wrong-user/wrong-product check where applicable;
5. idempotency/retry or duplicate-safety check for mutations;
6. pagination/filter/bound checks for collections;
7. native/compatibility/read-model consistency after a lifecycle transition;
8. lifecycle phase, mark-health, market-hours or contract-status gate where the route admits one.

## 7. Delivery phases and gates

### Phase 0 — Contract baseline and harness

Deliver:

- `routes.json`/order-type allowlist and the gap decisions in §3;
- deterministic fixture stack/profile and exact-Decimal oracle;
- `API-CON-01`–`07` foundation cases and CI/local runner;
- convert one existing happy-path flow (spot + perp) to public REST only as the first smoke.

Gate: the contract manifest has zero unowned public routes; the deterministic stack can advance
clock/marks without external dependencies; all foundation cases pass twice consecutively on a
fresh stack.

### Phase 1 — Spot and perpetual functional matrix

Deliver `API-SPT-01`–`11` and `API-PER-01`–`08`, including all exposed order types, cancel/amend/
batch/mass-cancel, position lifecycle, transfers, funding, mark gates and liquidation.

Gate: order-type and position matrices for spot/perp have no unassigned cell; restart/retry and
native-vs-compatibility consistency pass.

### Phase 2 — Delivery and options functional matrix

Deliver `API-DLV-01`–`07` and `API-OPT-01`–`08`, including inverse settlement, close-only/expiry
halt, option exercise/cash settlement, close-only gates and batch/STP flows.

Gate: controlled-clock lifecycle tests settle once, leave immutable settlement/exercise records,
and reconcile all balances/positions through public REST.

### Phase 3 — Cross-product hardening and CI

Deliver `API-X-01`–`04`, full route coverage report, CI job and release gate. In parallel, begin
Track B items from the report:

| Report item | Relationship to Track A |
|---|---|
| T-001/T-002 price-time and quantization | Golden/property core tests remain Track B; Track A pins public filter/order-type behavior and catches API-visible mismatches |
| T-003/T-004 ledger invariants/idempotency | Track A tests observable balances/idempotency through REST; Track B proves internal invariants and outbox/crash safety |
| T-005 Raft snapshot/restart | Track A adds REST read-after-restart continuity; full fault matrix stays Track B |
| T-006/T-007/T-008/T-009 mark/funding/margin/liquidation/ADL | Track A covers public lifecycle scenarios with controlled inputs; Track B adds differential/property liquidation models and fault paths |
| T-010/T-011 delivery close-only/expiry/inverse PnL | Track A covers public state transitions and settlement reads; Track B adds golden/state-machine and fault tests |
| T-012/T-013/T-014 options payoff/exercise/settlement quorum | Track A covers public exercise/settlement outcomes; Track B proves formulas, quorum and missing-source faults |
| T-015 REST/WebSocket schema | Track A implements the REST half; WebSocket schema/stream test remains follow-up |
| T-016/T-017/T-018 FIX/SBE, Raft linearizability, soak | Track B/nightly, not API functional scope |

Gate: CI runs the fast Track A smoke on PRs and the full deterministic matrix on schedule/release;
coverage manifest fails on any undocumented route or missing test; Track B P0 golden/property
tests have owners and schedules.

## 8. Decisions required to finish the plan

1. **Public v11 order shapes:** expose market-to-limit, trailing stop, peg and STP fields on the
   native REST ticket, or correct `API_REFERENCE.md` to list them as engine-only. Tests must pin
   one answer.
2. **Lifecycle fixture control:** approve the test-only clock/mark/settlement-source mechanism
   (sidecar HTTP or worker CLI hooks) used to trigger funding, liquidation, delivery expiry and
   option expiry deterministically.
3. **Observability gaps:** confirm waterfall/funding/ADL/liquidation outcomes are observable via
   existing user REST reads, or add the minimal read projections before writing those assertions.
4. **Compatibility parity scope:** require native-compatibility parity everywhere both surfaces
   claim support; for documented gaps, keep explicit rejection tests rather than silent skips.
5. **CI cadence:** decide which Track A suites gate PRs versus nightly/release once runtime and
   fixture-stack cost are measured.

## 9. Documentation follow-up

When implementation starts, update `docs/TESTING.md` with how to run the public REST suite and
link this plan; update `docs/API_REFERENCE.md` wherever the contract inventory resolves a
mismatch so docs, tests and implementation share one order-type and route allowlist.


## 10. Track B semantic and recovery assurance (#68b delivered)

Status (2026-12-31): the semantic/recovery cases below are checked into their owning crates and
run in the ordinary `cargo test` CI matrix (the engine goldens also have `tests/replay/run-all.sh`
and the RAFT matrix has its isolated acceptance runner). They prove internal economic and
durability claims through deterministic or seeded in-process tests; they are not a substitute for
the Track A public-REST suite and do not certify consensus or production safety by themselves.

| Report item | Delivered evidence |
|---|---|
| T-001/T-002 price-time, quantization and golden matching | `match_engine/src/order_book/property_tests.rs` (randomized differential reference book plus mixed order/fee and schema-v11 invariants and deterministic replay), `conformance_tests.rs` (golden lifecycle matrix for FOK, iceberg, stops, amend, pegging, STP, expiry and v11 shapes), `tests/cluster/test_exactness.rs` (18-decimal exactness through API/events/snapshot) and `match_engine/tests/replay/` (checked-in order-to-event golden traces, including fee/overflow cases). |
| T-003/T-004 ledger invariants, conservation and idempotent outbox | `ledger/src/state.rs` (`validate`, randomized intent lifecycle + snapshot/rollback/projection tests), `perp_ledger/src/state/tests.rs` (`randomized_margin_fills_and_rejects_preserve_conservation_invariants`, funding/liquidation/ADL waterfalls, deterministic replay), `options_ledger/src/state.rs` (`randomized_options_fills_and_cancels_preserve_conservation_invariants`, bridge/expiry/fee invariant suites), `delivery_ledger/src/state/tests.rs` (`randomized_delivery_fills_and_cancels_preserve_conservation_invariants`, `outbox_leases_are_exclusive_persist_snapshots_and_expire_once`) plus the per-ledger replicate-lease tests (`ledger`/`perp`/`options`/`delivery`) and dispatcher idempotency tests (`ledger/tests/dispatch_e2e.rs`, `dispatch_batch.rs`). |
| T-005 Raft snapshot, restart and fault injection | `match_engine/tests/cluster/test_restart.rs`, `test_snapshot.rs`, `test_failure.rs`, `test_quorum.rs`, `test_partition.rs`, `test_log_reversion.rs`, `test_late_join.rs`, `test_determinism.rs`, `test_transport.rs` and `test_async_wal.rs` (the 20-case `docs/RAFT_EDGE_CASE_TEST_MATRIX.md` suite), plus ledger HA/recovery suites `ledger/tests/cluster.rs`, `perp_ledger/tests/perp_ha.rs`, `options_ledger/tests/options_ha.rs` and the new `delivery_ledger/tests/semantic_recovery.rs` snapshot-restart outbox-lease case. |
| T-006/T-007/T-008/T-009 mark, funding, margin, liquidation and ADL | `perp_ledger/src/state/tests.rs` (funding chunks, margin lifecycle, partial/full liquidation, insurance shortfall/ADL waterfall, reduce-only guards, deterministic state hash), `perp_ledger/src/mark.rs` (stale/quorum/divergence rejection and fixture parsing) and `perp_ledger/src/bin/perp-mark.rs` (failed/slow venue freshness and no duplicate trigger). `delivery_ledger/src/liquidation.rs`, `mark.rs` and `bin/delivery-mark.rs` cover the delivery mark/risk and never-publish-mock-on-live-failure paths. |
| T-010/T-011 delivery close-only, expiry, inverse PnL and settlement faults | `delivery_ledger/src/state/tests.rs` (inverse fill/close/flip accounting, status gates, paged idempotent settlement, insurance shortfall, admin close) and new `delivery_ledger/tests/semantic_recovery.rs`: HTTP/source failure and unhealthy-window fail-closed behavior, static fallback only when the mark window is unusable, exact single settlement, replicated-settlement adoption by a restarted worker, and snapshot restart preserving an exclusive outbox lease. |
| T-012/T-013/T-014 options payoff, exercise, settlement quorum and source faults | `options_ledger/src/pricing.rs` (Black-Scholes reference, put-call parity, IV round-trip, finite-difference Greeks), `options_ledger/src/risk.rs` (quorum outlier/stale filtering and move guard), `options_ledger/tests/options_e2e.rs` (payoff/exercise/insurance waterfalls, partial fills, snapshot/canonical parity), `options_ledger/tests/workers.rs` (`expiry_worker_advances_close_only_halt_and_settlement_across_restarts`, file-quorum outlier case, missing-source fail-closed case and new `expiry_worker_rejects_unhealthy_http_sources_then_settles_from_quorum` covering HTTP failure, malformed JSON, stale samples, quorum recovery and restarted-worker adoption). |
| T-015 REST/WebSocket schema; T-016 FIX/SBE; T-017 Raft linearizability; T-018 soak | Track A owns the REST half of T-015; WebSocket schema and FIX/SBE/soak remain separate follow-ups (with the RAFT read-policy/failover/lease cases and benchmark/soak jobs recorded in `docs/TESTING.md`). They are not claimed as part of #68b's REST-independent semantic/recovery closure. |

Run the fast deterministic matrix locally with:

```shell
cargo test --manifest-path match_engine/Cargo.toml
cargo test --manifest-path ledger/Cargo.toml --locked
cargo test --manifest-path perp_ledger/Cargo.toml --locked
cargo test --manifest-path options_ledger/Cargo.toml --locked
cargo test --manifest-path delivery_ledger/Cargo.toml --locked
```

The engine replay goldens are run with `./match_engine/tests/replay/run-all.sh`; the isolated
Raft acceptance evidence is produced by `python3 scripts/raft-edge-acceptance.py`.
