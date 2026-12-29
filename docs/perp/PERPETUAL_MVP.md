# Perpetual V1 MVP

The V1 MVP is the first end-to-end vertical slice that runs every perpetual
component together:

```text
Browser order desk
  └─ BFF (order_system)
       ├─ perp engine  ── matches BTC/USDT
       ├─ spot ledger  ── USDT balances + perp escrow
       └─ perp ledger  ── collateral, positions, intents/outbox, bridge table
                            ▲                 │
                            │ binds/fills     │
                     perp-dispatcher     perp-ingestor
                            │                 ▲
                            └──── engine ─────┘

perp-bridge: spot escrow ⇄ perp collateral
perp-mark:   Binance/OKX/Bybit ⇄ index/mark ⇄ trigger worker ⇄ perp ledger
             (mark ticks stay off-ledger; only checkpoints/decisions write)
perp-funding: live mark ──cumulative index──► bounded funding sweep
perp-liquidator: mark crash ──StartLiquidationAuction──► outbox ──► engine
                 ├─ engine ADL + insurance backstop at bankruptcy price
                 └─ waterfall only for an unfilled auction
```

The spot ledger is used as custody/escrow only. Perp fills never touch the spot
ledger; only explicit user deposits/withdrawals cross through `perp-bridge`.

## One command

```sh
./scripts/demo-perp-mvp.sh
```

The BFF API listens on `http://127.0.0.1:24500` (the script prints how to start the trading
terminal against it). It builds and starts:

| Component | Address |
|---|---|
| Order BFF | `127.0.0.1:24500` |
| Perp engine (HTTP/gRPC) | `127.0.0.1:24501` / `:25501` |
| Spot ledger API/Raft | `127.0.0.1:27500` / `:27501` |
| Perp ledger API/Raft | `127.0.0.1:27600` / `:27601` |
| Index/mark service | `127.0.0.1:27700` (`/v1/mark/1`) |
| Funding / liquidator | child processes, logs under the data dir |
| Dispatcher / ingestor / bridge / mark | child processes, logs under the data dir |

It configures the BTC/USDT symbol and perp instrument, funds users `1` and `2`
with spot USDT, and starts the dispatcher, ingestor, bridge, index/mark,
funding and liquidation workers. The BFF target carries `perpMarkAddr`, so a stale/unhealthy mark or an
out-of-band limit price is rejected before the ledger reservation and engine
write. The lab mark uses the deterministic 60000 mock so the demo orders stay
in band; `perp-mark --probe --live` exercises the real venues.

Data and logs default to `/tmp/matchengine-perp-mvp`. Override with
`MVP_DATA_DIR` or the individual `MVP_*` variables in the script.

For the single-node **spot + perpetual** stack (one symbol each, no OrbStack or
Kubernetes), use `./scripts/demo-local-mvp.sh`; `--smoke` runs
`scripts/local-stack-smoke.py`. Ports, the spot flow and the resource profile are in
[`RUNBOOK.md`](../RUNBOOK.md#bare-metal-single-node-demo-no-orbstack).

### Self-test

```sh
MVP_SMOKE=1 ./scripts/demo-perp-mvp.sh
```

The smoke mode drives the real HTTP/UI-facing APIs:

1. deposit spot USDT into perp collateral for both users,
2. wait for the bridge transfers to complete,
3. place a resting user-1 buy and a crossing user-2 sell,
4. place a market buy against a resting user-2 sell,
5. reduce-only close both positions (resting reduce-only buy + market sell),
6. settle one funding epoch after the positions exist (the long pays the short),
7. withdraw part of user-1 collateral and wait for completion.

It prints
`MVP smoke OK: limit+market+reduce-only close; deposit/withdraw complete (flat)`
and exits. A failed run leaves the component logs in the data directory.

## Kubernetes / OrbStack

The control plane now owns the perp market through the `PerpLedgerService`
CRD. Apply [`k8s_control_plane/deploy/perp-btcusdt.yaml`](../../k8s_control_plane/deploy/perp-btcusdt.yaml)
to create a dedicated BTC/USDT perp engine shard (`me-perp-btcusdt`), the
perp-ledger StatefulSet, the instrument bootstrap ConfigMap, the
dispatcher/ingestor/bridge workers, the operator-rendered `perp-btcusdt-mark-1` service (plus funding/liquidator workers), a NATS-fed market-data service, a dedicated
the shared `orders` BFF and shared terminal carry the perp target. The manager API is:

```text
GET/POST /api/v1/perp-ledger-services
GET      /api/v1/perp-ledger-services/{name}
GET      /api/v1/perp-ledger-services/{name}/manifests
POST     /api/v1/perp-ledger-services/{name}/upgrade
GET      /api/v1/images?perpLedgerService={name}
```

The operator resolves each market's engine leader Service from the referenced
`TradingSymbol`/`SymbolShard`, resolves the spot escrow address from
`spec.spotLedger`, and renders the perp NetworkPolicy admits the bridge to the
spot ledger and `match-perp-ledger` workers to the engine gRPC listener. The
elected perp-ledger pod reads `/etc/perp/instruments.json` and configures the
instrument idempotently.

The OrbStack integration test seeds two spot users, then runs the real BFF:

```sh
kubectl apply -f k8s_control_plane/deploy/perp-btcusdt.yaml
USER_A=103 USER_B=104 SEED=1 PRICE=47000 ./scripts/perp-mvp-k8s-smoke.sh http://orders.match-eu-1.example
```

`PRICE` must stay inside the instrument's mark band (the live BTC mark is around 47k, so the old
hardcoded 60k is outside the 5% band); `RUN_ID` namespaces the smoke's client keys.

The smoke output is
`K8s perp smoke OK: limit+market+reduce-only close; deposit/withdraw complete (flat)`.
The lab runs three perp-ledger voters with `walSync: true`. A fresh three-voter
cell initializes directly; an existing cell scales through
`perp-cli add-learner` / `change-membership` (the CRD warns that the operator
does not perform the membership change itself). The client follows
`ForwardToLeader`; the live cell survived a graceful leader delete, and the
three-voter `perp_ha` test also covers a hard leader kill.
The live cell was recovered from the v13 crash-loop on `arm64-v20`; a full fill retires a pending
cancel/amend outbox record, a terminal cancel is idempotent, and the dispatcher treats an engine
`Rejected(OrderNotFound)` cancel as terminal. The recovery found a stale cancel with ~52M attempts
and cleared it with `perp-cli cancel`.

The namespace-scoped lab endpoints are:

| Endpoint | URL |
|---|---|
| Shared trading terminal | `http://terminal.match-eu-1.example/` |
| Manager console and API | `http://console.match-eu-1.example/` |
| Shared order BFF API | `http://orders.match-eu-1.example/api/v1/` |
| Perp market data (HTTP) | `http://ws-perp-btcusdt.match-eu-1.example/` |
| Perp market data (WebSocket) | `ws://ws-perp-btcusdt.match-eu-1.example/ws` |
| Perp ledger API (in-cluster) | `perp-btcusdt.match-eu-1.svc.cluster.local:7200` |
| Index/mark API (in-cluster) | `perp-btcusdt-mark-1.match-eu-1.svc.cluster.local:7300` |

The shared terminal serves both products: use the **Spots** and **Perpetuals**
tabs to move between the spot and perp books; the market menu is filtered to
the active product.
The dedicated perp-only BFF/terminal are no longer part of this path; the same
`orders` BFF carries the perp target.

The market-data service is NATS-fed (`md.eu-1.perp`, stream base 2001) and
serves both profiles: raw `/ws/<symbol>@<stream>`, combined
`/stream?streams=...`, terminal `/ws`, plus `/info`, `/health`, `/ready` and
TDengine-backed `/klines`/`/bars`. Its streams are `bookTicker`, `trade`,
`depth@100ms`/`depth@1000ms`, `depth5/10/20` and `kline_1s`/`kline_1m` for
`btcusdt-perp` (symbol id 9). `perp-mark` publishes the same observation on
`md.eu-1.perp.mark.1`, and the service subscribes for `markPrice` /
`markPrice@1s` (HTTP `/v1/mark/1` remains the fallback) and projects
`/fapi/v1/premiumIndex`, `/fapi/v1/indexPriceKlines` and
`/fapi/v1/markPriceKlines` from the durable tick history. The terminal proxies
the same service at `http://terminal.match-eu-1.example/md/*`. The OrbStack example enables TDengine history for the
perp feed (`spec.history` in the manifest), so the chart loads bars from the
existing `market_bars` database. The mark service writes a coarse checkpoint
every 60 s and `/api/v1/perp/account` carries the mark/risk view; mark-based uPnL
panels are shown in the terminal (the #46g P2 read-budget residual is complete).

## Trading terminal

`trading_terminal/` is the full Binance-style UI. The MVP launcher also starts
the market-data WebSocket service on `127.0.0.1:24800`; run the terminal dev
server against the local stack:

```sh
cd trading_terminal
TERMINAL_MD_UPSTREAM=http://127.0.0.1:24800 \
TERMINAL_DESK_UPSTREAM=http://127.0.0.1:24500 \
npm run dev -- --port 24600
```

Open <http://localhost:24600/>. The selected BTC/USDT target is labelled
`PERP`/`isolated`; a Binance-style contract strip above the chart shows the live
**Mark Price**, **Index Price**, funding rate/countdown and next funding from
the public `<symbol>@markPrice@1s` stream, the 5-minute history endpoint adds
24h change/high/low/USDT volume, and the replicated perp risk adds open
interest. The chart draws the mark as a dashed price line and offers
1s/1m/5m/15m/1H/4H/1D intervals; the order book has a tick-based precision
selector. The ticket has leverage, base-volume limit/market orders, a
reduce-only toggle and the isolated account's margin balance, maintenance
margin and margin ratio. The **Positions** tab shows symbol, size, entry, mark,
uPnL, ROE, margin and liquidation price with a reduce-only **Close** and a
TP/SL editor that places full-size mark conditionals. The ticket has a
conditional (mark-trigger) mode, and the **Conditional** tab lists/cancels the
durable TP/SL records. A ledger-backed collateral wallet handles spot ↔ perp
transfers with state.

![Perpetual terminal: public mark/index strip, 8-level book, mark line and positions](./trading-terminal-perp.png)

The header's **Trade / Wallet** switch opens the full Wallet page: spot and
perp account cards, a spot ↔ perp **transfer** form with `Max` and validation,
the durable transfer history (time, direction, amount, state, reason) and open
positions/all-target balances. The wallet also shows funding, insurance-pool,
open-interest, margin-ratio and ADL-rank cards from the replicated perp state.
It follows the private-stream snapshot and uses `/api/v1/assets`,
`/api/v1/wallet/transfers`, `/api/v1/perp/positions` and `/api/v1/perp/account`
for reconciliation, so it also works while the Trade view is on a spot market.
The OrbStack terminal is rolled to
`matchengine-trading-terminal:arm64-v40`.

## Manual demo

1. User `1` is in the ticket's **User ID** field.
2. In **Collateral wallet**, enter `1000` and click **To Perp**; wait for the
   transfer state to become `complete`.
3. Place a **Buy 0.1 BTC @ 60000** limit order.
4. Change **User ID** to `2`, deposit collateral for that user, then place a
   **Sell 0.1 BTC @ 60000** order.
5. The wallet's **Perp positions** table shows `+0.1` for user 1 and `-0.1` for
   user 2 after the fill.
6. To close, tick **Reduce-only** and submit the opposite side (limit or
   market). A reduce-only order reserves no new initial margin and cannot flip
   the position.
7. Click **To Spot** to transfer collateral back; the perp free balance drops
   and the spot user balance increases once the transfer completes.

Without the browser:

```sh
./perp_ledger/target/debug/perp-cli --perp-addr 127.0.0.1:27600 positions --user 1
./perp_ledger/target/debug/perp-cli --perp-addr 127.0.0.1:27600 account --user 1 --asset USDT
./ledger/target/debug/ledger-cli --addr 127.0.0.1:27500 account --user 1 --asset USDT
```

## What works in V1

- Linear, isolated, USDT-margined BTC/USDT perp on the existing engine.
- Limit and market orders, base-volume enforcement, and a **Reduce-only**
  ticket toggle for closing without reserving new initial margin.
- Durable `PlacePerpIntent` → sole-writer dispatcher → engine → ordered
  ingestor → positions/PnL.
- Cancel and amend through the BFF/ledger path.
- Unsupported perp shapes are rejected before the dispatcher/engine: stop,
  iceberg and quote-volume tickets return a clear API error.
- Price and quantity must be exact multiples of the instrument `price_tick` and
  `qty_step`. The ticket and BFF check them before a margin hold or durable
  intent, and the error names the step (for example, `0.0001 BTC`); otherwise
  the engine would reject the order later as `invalid_order`.
- Spot→perp and perp→spot collateral transfers with a replicated transfer
  table, crash-resumable idempotent legs, and reconciliation.
- `bridge_not_backed` pauses new risk if the spot escrow does not cover perp
  user collateral; cancels/reductions still work.
- Funding: `perp-funding` drives the bounded cumulative-index sweep with 8/N
  normalization; `perp-mark` and the workers keep marks off-ledger.
- Liquidation: `perp-liquidator` proposes mark-price partial-first decisions;
  the ledger settles at the position's current equity (the decision-time
  bankruptcy adjusted for any funding before the fill) and runs the grouped
  insurance, ADL (profitable margin clawback) and socialized-loss waterfall.
  The risk pipeline test opens a 10x long, settles funding, drops the mark and
  verifies the full dispatcher/ingestor path. In the OrbStack cell, funding settled epochs 1–5 and a
  mark drop from 60000 to 54000 liquidated users 101/107, with the deficit clawed back from user
  102's profitable short and the insurance pool balanced. See
  [`LIQUIDATION_AND_FUNDING.md`](./LIQUIDATION_AND_FUNDING.md).
- Wallet and position views in the trading terminal; `/api/v1/assets`,
  `/api/v1/wallet/transfers`, `/api/v1/perp/positions` and `/api/v1/perp/account` for clients.
- The engine shard and perp ledger each run three voters in the lab; the perp ledger has a
  three-voter leader-kill test and a live graceful leader kill, and `PerpLedgerClient` follows the
  new leader (redirect cache, member fallback and a `min_seq` read barrier). The Kubernetes
  `PerpLedgerService` CRD is implemented. The index/mark service supports live
  Binance/OKX/Bybit fetching, a normalized file and a deterministic mock; the
  lab deployment uses the mock so demo orders stay in band. External-oracle
  evidence is lab-limited (single network vantage point). Funding, the
  mark-price liquidation/insurance/ADL waterfall, engine-order ADL, the
  bankruptcy-price backstop auction, the 100k drill and the latency SLO are
  wired and tested; cross-margin/portfolio shortfall and dynamic curves remain
  later policy slices. See
  [`LIQUIDATION_AND_FUNDING.md`](./LIQUIDATION_AND_FUNDING.md). No TLS/auth.
  Multi-voter perp cells use the leader-aware client; scaling an existing cell
  still requires the perp admin RPCs.
- The launcher uses `--wal-sync false` for the two demo ledgers so the local
  stack starts quickly; use the normal fsync configuration for durability or
  crash-recovery evidence. The bridge/recovery tests run with fsync enabled.

## Relevant code

- `perp_ledger/src/bridge.rs` — bridge worker and reconciliation.
- `perp_ledger/src/mark.rs` — index aggregation, three-reference mark, exchange
  adapters and the deterministic trigger pass.
- `perp_ledger/src/bin/perp-mark.rs` — mark publisher (NATS + HTTP),
  checkpoint writer and live trigger worker.
- `perp_ledger/src/funding.rs` and `src/bin/perp-funding.rs` — funding math and
  the bounded sweep producer.
- `perp_ledger/src/liquidation.rs` and `src/bin/perp-liquidator.rs` —
  partial-first sizing and the mark-price liquidation proposer.
- `perp_ledger/src/state.rs` — `StartLiquidationAuction`, engine ADL/backstop, bankruptcy settlement,
  insurance/ADL/socialized-loss waterfall and `FundInsurance`.
- `perp_ledger/src/bin/perp-cli.rs` — instrument/account/position admin.
- `order_system/src/state.rs` — `wallet_transfer`, `wallet_transfers` and
  `perp_positions`.
- `scripts/demo-perp-mvp.sh` — full-stack perp launcher and smoke harness.
- `scripts/demo-local-mvp.sh` — single-node spot+perp launcher (no Kubernetes);
  `--smoke` runs `scripts/local-stack-smoke.py`.

See also [`MARK_PRICE.md`](./MARK_PRICE.md),
[`LIQUIDATION_AND_FUNDING.md`](./LIQUIDATION_AND_FUNDING.md),
[`PERPETUAL_DESIGN.md`](./PERPETUAL_DESIGN.md) and
[`perp_ledger/README.md`](../../perp_ledger/README.md).
