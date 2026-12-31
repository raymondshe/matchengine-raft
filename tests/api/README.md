# Public REST functional suite (Rust)

This is the Track A public REST functional suite from
TODO #68 — Public REST functional assurance ([detailed plan](../../docs/API_FUNCTIONAL_TEST_PLAN.md)), implemented as a
small standalone Rust crate under `tests/api/`. It talks plaintext HTTP/1.1 to the BFF with a
std-only `TcpStream` client, so it has no async runtime, no Python dependency and a small runtime
footprint. It follows the same directory-per-case + `run-all.sh` layout as
[`match_engine/tests/replay`](../../match_engine/tests/replay/README.md).

## Layout

```text
tests/api/
  Cargo.toml / Cargo.lock / build.rs   # standalone crate; build.rs discovers case directories
  run-all.sh                           # loops executable cases/*/*/run.sh
  src/
    client.rs                          # raw HTTP/1.1 client, redacted history, HMAC helpers
    assertions.rs                      # shared error envelope, rate/retry, leak and polling checks
    oracle.rs                          # exact rust_decimal accounting / fill / position models
    stack.rs                           # profile, settings, run-scoped users, ledger seeding
    routes.rs                          # route manifest schema + source attribute parity
    trading.rs                         # shared spot/perp order/book/account/transfer helpers
    delivery.rs / options.rs           # shared delivery/options public-REST helpers
    fixtures.rs                        # fixture-only ledger CLI / rolling-replica hooks
    flows.rs                           # reusable public-REST flows and no-mutation snapshots
    runner.rs                          # CLI, case execution and JSON/JUnit reports
  cases/
    <suite>/<CASE_ID>/
      case.rs                          # CASE_ID, CASE_NAME, SUITE, DESCRIPTION, run(ctx)
      run.sh                           # one-case cargo entrypoint
      README.md                        # short scenario note
  manifests/
    profiles.json                      # deterministic fixture profile and known gap flags
    routes.json                        # all public routes -> case IDs or exclusion reason
```

`build.rs` scans `cases/*/*/case.rs` and generates the case registry inside the crate. A new case
only needs a new directory (`case.rs` + executable `run.sh`); there is no central list to edit.

## Run

From the repository root with the quickstart/OrbStack lab running on
`http://127.0.0.1:8080`:

```shell
./tests/api/run-all.sh                 # every implemented case (46)
./tests/api/run-all.sh spot            # one suite (foundation|smoke|spot|perp|delivery|options|cross_product)
./tests/api/run-all.sh contract        # route manifest/source parity check only
./tests/api/cases/foundation/API-CON-01/run.sh
```

`run-all.sh` sets a unique `API_TEST_RUN_ID` per case so every case seeds its own user block and
never shares a mutating user with another case. The runner also supports filters and machine
reports directly:

```shell
cargo run --release --locked --manifest-path tests/api/Cargo.toml -- \
  --case API-CON-03 --case API-SMOKE-01 \
  --json-report tests/api/reports/run.json \
  --junit-report tests/api/reports/run.xml

cargo run --release --locked --manifest-path tests/api/Cargo.toml -- --list
cargo run --release --locked --manifest-path tests/api/Cargo.toml -- --check-contract
```

`--case` and `--suite` are repeatable. A non-zero exit means a case failed or the fixture/contract
check failed. `--json-report` contains captured request history (headers/API keys redacted), the
profile, run id, run-scoped user base and seed result; `--junit-report` is suitable for CI.

Unit tests cover the harness (client, oracle, assertions, routes, stack, runner and pure case
helpers) without needing the live stack:

```shell
cargo test --manifest-path tests/api/Cargo.toml --locked
cargo clippy --manifest-path tests/api/Cargo.toml --locked --all-targets -- -D warnings
cargo fmt --manifest-path tests/api/Cargo.toml -- --check
```

## Environment

| Variable | Default | Purpose |
|---|---|---|
| `API_TEST_BASE_URL` | profile `default_base_url` (`http://127.0.0.1:8080`) | OrbStack lab open API origin (`/api/v3`, `/fapi/v1`, `/eapi/v1`, `/options/v1`, `/delivery/v1`, `/api/v1`); plaintext `http://host[:port]` only |
| `API_TEST_RUN_ID` | generated timestamp-pid | Seeds the run-scoped user block and client-id prefix |
| `API_TEST_USER_ID` / `API_TEST_FIXED_USER` | profile `fixed_user` (`1000`) | Fixed account used by every user slot; default is Quickstart user `1000` |
| `API_TEST_UNIQUE_USERS` | `0` | `1` disables the fixed user and allocates the run-scoped seeding block from `API_TEST_USER_BASE`/`run_id` |
| `API_TEST_USER_BASE` | derived from `run_id` | Explicit seed/user block base when unique mode is enabled (use a free shard-1 range) |
| `API_TEST_SEED_MODE` | `auto` | `auto` (use `kubectl` when present, else skip) · `kubectl` (fail if seed fails) · `skip` (pre-seeded users) |
| `API_TEST_REQUIRE_SEED` | `0` | Fail instead of falling back when `kubectl`/seed fails |
| `API_TEST_PROFILE` | `tests/api/manifests/profiles.json` | Fixture profile path |
| `API_TEST_MANIFEST` | `tests/api/manifests/routes.json` | Route coverage manifest path |
| `API_TEST_NAMESPACE` / `API_TEST_LEDGER_POD` / `API_TEST_LEDGER_CONTAINER` / `API_TEST_LEDGER_ADDR` | profile seed values (`match-quickstart`, `quick-spot-ledger-1-0`, empty, `127.0.0.1:7110`) | `kubectl exec … ledger-cli seed` target |
| `API_TEST_TIMEOUT` | profile timing (`20` seconds) | BFF HTTP and poll timeout |
| `API_TEST_EAPI_API_KEY` / `API_TEST_EAPI_API_SECRET` | unset | Optional signed `/eapi/v1` private positive/auth matrix |

The default profile targets the OrbStack lab front door on `http://127.0.0.1:8080` and uses the
pre-provisioned account `fixed_user: 1000` for all user slots. Fixed-user mode does not call
`kubectl` or the ledger seeder; the runner waits for public `/health`, `/ready` and the public
asset read for user `1000` before starting cases. Tests are state-relative for user `1000`'s
pre-existing position, orders and transfers so consecutive runs remain valid.

Unique-user mode (`API_TEST_UNIQUE_USERS=1`, or set `API_TEST_USER_ID` to another fixed id) seeds
a fresh 32-user block through:

```shell
kubectl -n match-quickstart exec quick-spot-ledger-1-0 -- \
  /usr/local/bin/ledger-cli --addr 127.0.0.1:7110 seed \
  --users <first-last> --fund USD=1000000 --fund GBP=1000000 \
  --fund USDT=1000000 --fund BTC=100 --fund ETH=1000 --fund SPYI=1000000
```

The ledger-cli `seed` command tops up only users below target, so it is idempotent for retries.
The runner never asserts on internal/legacy routes, internal ledger gRPC, operator hooks or engine
`/write`/`read`; seeding/account selection is the only fixture boundary.

## Exact decimals and assertions

- Public decimal fields must be JSON **strings**. `oracle::parse_decimal_value` rejects JSON
  numbers (including integer/floats), so a precision regression cannot pass through `serde_json`'s
  numeric parser.
- `oracle.rs` uses `rust_decimal` with `from_str_exact`, plus independent models for balances,
  spot fills/fees, linear perp open/add/reduce/close/flip, option premium, perp initial margin and
  inverse delivery PnL. No price, quantity, fee, margin or PnL arithmetic uses `f64`.
- `assertions.rs` checks the shared error envelope (`code`, `msg`, `kind`, `retryable`,
  `retryAfterMs`, `data`, plus the native `error` compatibility object), `429`/`418` and
  `Retry-After`, the three `X-MBX-*` headers, internal topology leaks, lifecycle states and
  bounded polling where timeouts are never treated as rejections.
- No-mutation checks capture a stable public snapshot (assets, spot/perp orders, perp positions
  and conditionals, options positions, transfers) before and after rejected requests.

## Manifest, profile and Phase 0–3 coverage

- `manifests/routes.json` contains all **131** public product/stream routes extracted from
  `order_system/src/*.rs` (4 internal `/health`, `/ready`, `/metrics` and `/latency/status`
  routes excluded): **125 implemented, 11 planned, 6 excluded, 0 unowned**. Every route has at least
  one case ID or an explicit exclusion reason and sorted `implemented_case_ids`. WebSocket stream
  routes and the operator `/api/v1/symbol` route are excluded with reasons. `API-CON-01` and
  `--check-contract` (`./tests/api/run-all.sh contract`) fail if source and manifest diverge. The
  manifest also pins the per-surface order-type allowlist and **43 known gaps**.
- `manifests/profiles.json` pins quickstart symbols (`GBPUSD`, closed `SPYIUSD`, `BTCUSDT-PERP`,
  delivery `BTCUSD-270326`/expired `BTCUSD-261225`, options `QQQ-270212-650-C`), precision,
  fees/leverage, user slot mapping and known-gap flags. Fixture hooks in `src/fixtures.rs` cover
  seeding/isolation users, perp funding settlement (`perp-cli funding-settle`), delivery expiry
  (`delivery-expiry --once`), options close-only status toggles (`options-cli set-status`), expired
  delivery settlement setup (`delivery-cli`), and a rolling replacement of one ready `quick-orders`
  replica for `API-X-02`. Clock/mark/settlement-source and worker/ledger restart controls that the
  shared quickstart lab cannot safely provide are explicit manifest gaps.
- Implemented cases (46):
  - `API-CON-01`–`API-CON-07` (`foundation/`): contract/order-shape allowlists, auth/rate limits,
    exact-decimal oracle, pagination, error envelopes, idempotency and ambiguous 202 intents.
  - `API-SMOKE-01` (`smoke/`): public-REST spot + perp happy path with exact accounting.
  - `API-SPT-01`–`API-SPT-11` (`spot/`): spot order types/TIF/post-only/cancelReplace/iceberg/stops,
    pagination/history, round-trip fees and spot→perp/options/delivery transfers.
  - `API-PER-01`–`API-PER-08` (`perp/`): perp limit/market lifecycle, position accounting,
    conditional TP/SL, mark-health/price-band gates, funding fixture, liquidation fixture, batch/
    mass-cancel and cross-symbol/user isolation.
  - `API-DLV-01`–`API-DLV-07` (`delivery/`): contracts/mark, inverse GTC/IOC lifecycle, conditionals,
    positions/history, close-only/expiry halt, settlement records/idempotency and bridge/amend/cancel.
  - `API-OPT-01`–`API-OPT-08` (`options/`): metadata/chain/mark/quote, TIF/lifecycle/fees, margin and
    risk-epoch gates, STP field gap pins, position/account views, expiry/settlement gap pins,
    close-only gates, batch/mass-cancel and shared listen-key REST lifecycle.
  - `API-X-01`–`API-X-04` (`cross_product/`): cross-product isolation, rolling BFF replica
    read-after-restart continuity, exact fee/PnL/transfer/funding conservation and parallel
    idempotency/cancel-amend/batch/near-limit weight bursts.

Known gaps pinned by explicit tests or profile flags (see `routes.json.known_gaps`):

- Actix extractor failures (malformed JSON 400, wrong content type 415) return `text/plain`; the
  payload-limit 413 may be BFF `text/plain` or an HTML page from the 8080 front door; unknown
  route/method return empty `404`/`405` instead of the shared envelope.
- Unknown query parameters and unknown JSON ticket fields are ignored; native `client_order_id`
  longer than the documented 128 bytes is currently accepted and rests.
- `/api/v3/klines` and `/fapi/v1/klines` return `503 -1001` without a market-data history service.
- `/fapi/v1/exchangeInfo` advertises `STOP`/`STOP_MARKET`/`TAKE_PROFIT`/`TAKE_PROFIT_MARKET` while
  `/fapi/v1/order` accepts only `LIMIT`/`MARKET`.
- `/eapi/v1/index` requires `underlying=QQQUSD` (api underlying) and `/eapi/v1/depth` accepts
  `10|20|50|100|500|1000` (source contract, narrower than docs); options private positive tests
  need configured `--options-api-key`; options `PlaceTicket` has no STP field.
- `/api/v3/order` and `/fapi/v1/order` `orderId` lookups do not check `userId` ownership;
  `origClientOrderId` lookup is owner-scoped. Pinned by `API-CON-06` and recorded as a known gap.
- `/fapi/v1/userTrades` `realizedPnl` and `/fapi/v1/income` `REALIZED_PNL` replay the retained
  fill window from a flat position, so with user `1000`'s pre-existing perp position they can
  disagree with `/api/v1/perp/account` `position.realized_pnl` (which uses the ledger weighted
  entry price). `API-SMOKE-01` pins both sides and the manifest records the projection gap.
- The live OrbStack options mark can report `healthy: false`/`degraded: true` with
  `sourceError: stale_underlying` when its external underlying quotes are stale; `API-CON-01`
  checks the degraded response shape rather than assuming external quotes stay fresh. A
  deterministic mark/clock fixture remains Phase 3 work.
- `X-MBX-*` rate headers apply to `/api/v3`, `/fapi/v1`, `/eapi/v1` and public market-data REST,
  not native `/api/v1`, `/options/v1` or `/delivery/v1`.
- Spot/perpetual compatibility quirks pinned by the matrix: spot `Day` TIF projects as `GTC` in
  compat order reads, native quote-volume market orders reject in ledger mode, compat `STOP_LOSS`
  is rejected while native parked stops work, and REST has no STP-owner identity field.
- Perpetual gaps: mark-health outage, funding shortfall/ADL auction and force-orders reads need
  fixture/route work; `/fapi/v1/income` lacks funding rows; liquidation trades carry an empty
  client order id.
- Delivery gaps: conditional trigger worker does not fire crossed-mark triggers, mark-health outage
  needs a fixture, reduce-only conditionals are not validated at placement, order history omits a
  created-seq cursor, time-driven expiry needs a clock fixture, settlement `user_id` filter is
  ignored, live settlement-payout needs a fixture, bridge-down needs a pause hook, and terminal
  amend returns `404 -2011` rather than `409`.
- Options gaps: retired contracts are retained in metadata but unresolved by quote/settlement
  target catalog, native `PlaceTicket` lacks STP and MARKET (MARKET exists only on signed `/eapi/v1`),
  shared QQQ ledger makes `/overview?symbol=` ledger-wide, default `leverage=0` risk re-mark uses 1x
  while quote/placement uses the 5x cap, signed private positive tests need `--options-api-key`,
  and expiry/exercise/settlement, stale risk-checkpoint and stale last-trade cutoff need controlled
  clock/pricer fixtures.
- Cross-product gap: `restart-worker-ledger-continuity-fixture-required` pins dispatcher, ledger,
  mark, settlement and expiry worker restarts mid-state; `API-X-02` exercises stateless BFF replica
  rolling replacement via `kubectl delete pod` on one of two ready `quick-orders` replicas.

## Adding a case

1. Create `tests/api/cases/<suite>/<CASE_ID>/` where `<suite>` is one of the manifest suites
   (`foundation`, `smoke`, `spot`, `perp`, `delivery`, `options`, `cross_product`).
2. Add `case.rs` with the module constants and `run`:

   ```rust
   use crate::assertions::TestResult;
   use crate::stack::TestContext;

   pub const CASE_ID: &str = "API-SPT-01";
   pub const CASE_NAME: &str = "Limit GTC maker/taker lifecycle";
   pub const SUITE: &str = "spot";
   pub const DESCRIPTION: &str = "Rest, partial/multiple fills, amend, cancel and exact balances.";

   pub fn run(ctx: &mut TestContext) -> TestResult<()> {
       Ok(())
   }
   ```

3. Copy a sibling `run.sh` (adjust `CASE_ID`) and make it executable. Use the existing
   `harness`/`flows` helpers rather than direct filesystem/internal-route access; assertions belong to
   public REST only.
4. Add the case ID to the appropriate routes in `manifests/routes.json` (and any new known gap),
   then run `./tests/api/run-all.sh contract` and the case.
5. Pure helper functions added for the case should have `#[cfg(test)]` coverage so
   `cargo test --manifest-path tests/api/Cargo.toml --locked` stays green.
