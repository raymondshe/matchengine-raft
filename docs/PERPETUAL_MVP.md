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
```

The spot ledger is used as custody/escrow only. Perp fills never touch the spot
ledger; only explicit user deposits/withdrawals cross through `perp-bridge`.

## One command

```sh
./scripts/demo-perp-mvp.sh
```

Open <http://127.0.0.1:24500/demo/>. The script builds and starts:

| Component | Address |
|---|---|
| Demo BFF / order desk | `127.0.0.1:24500` |
| Perp engine (HTTP/gRPC) | `127.0.0.1:24501` / `:25501` |
| Spot ledger API/Raft | `127.0.0.1:27500` / `:27501` |
| Perp ledger API/Raft | `127.0.0.1:27600` / `:27601` |
| Dispatcher / ingestor / bridge | child processes, logs under the data dir |

It configures the BTC/USDT symbol and perp instrument, funds users `1` and `2`
with spot USDT, and starts the dispatcher, ingestor and bridge worker.

Data and logs default to `/tmp/matchengine-perp-mvp`. Override with
`MVP_DATA_DIR` or the individual `MVP_*` variables in the script.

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
6. withdraw part of user-1 collateral and wait for completion.

It prints
`MVP smoke OK: limit+market+reduce-only close; deposit/withdraw complete (flat)`
and exits. A failed run leaves the component logs in the data directory.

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
`PERP`/`isolated`; the ticket has leverage, base-volume limit/market orders, a
reduce-only toggle, a ledger-backed collateral wallet (deposit/withdraw with
transfer state) and a **Positions** tab. uPnL shows `—` until the #46c mark
service supplies a checkpoint; margin/liquidation/realized fields are live.

## Manual demo

1. User `1` is in the ticket's **User ID** field.
2. In **Collateral wallet**, enter `1000` and click **Deposit**; wait for the
   transfer state to become `complete`.
3. Place a **Buy 0.1 BTC @ 60000** limit order.
4. Change **User ID** to `2`, deposit collateral for that user, then place a
   **Sell 0.1 BTC @ 60000** order.
5. The wallet's **Perp positions** table shows `+0.1` for user 1 and `-0.1` for
   user 2 after the fill.
6. To close, tick **Reduce-only** and submit the opposite side (limit or
   market). A reduce-only order reserves no new initial margin and cannot flip
   the position.
7. Click **Withdraw** to move collateral back; the perp free balance drops and
   the spot user balance increases once the bridge completes.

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
- Spot→perp and perp→spot collateral transfers with a replicated transfer
  table, crash-resumable idempotent legs, and reconciliation.
- `bridge_not_backed` pauses new risk if the spot escrow does not cover perp
  user collateral; cancels/reductions still work.
- Wallet and position views in the order desk; `/demo/api/assets`,
  `/demo/api/wallet/transfers` and `/demo/api/perp/positions` for clients.
- One engine voter, no external oracle/mark, no funding/liquidation/ADL, no
  control-plane CRD and no TLS/auth. Those are V1 follow-up slices.
- The launcher uses `--wal-sync false` for the two demo ledgers so the local
  stack starts quickly; use the normal fsync configuration for durability or
  crash-recovery evidence. The bridge/recovery tests run with fsync enabled.

## Relevant code

- `perp_ledger/src/bridge.rs` — bridge worker and reconciliation.
- `perp_ledger/src/bin/perp-cli.rs` — instrument/account/position admin.
- `order_system/src/state.rs` — `wallet_transfer`, `wallet_transfers` and
  `perp_positions`.
- `order_system/web/index.html` — collateral wallet and perp positions panel.
- `scripts/demo-perp-mvp.sh` — full-stack launcher and smoke harness.

See also [`PERPETUAL_DESIGN.md`](./PERPETUAL_DESIGN.md) and
[`perp_ledger/README.md`](../perp_ledger/README.md).
