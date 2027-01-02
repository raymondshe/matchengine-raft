# Runbook

> Engine commands below run from `match_engine/` or with
> `--manifest-path match_engine/Cargo.toml` from the repository root. Run the orchestration scripts
> from the repository root; standalone projects have their own manifests.

For a laptop-sized single-node demo that does not need Kubernetes, Docker, NATS or TDengine,
start with the bare-metal section below. It runs one spot symbol and one perpetual symbol
against single-voter ledgers and engines, includes spot/perpetual simulators and measured
resource use, and the OrbStack recipe that follows is the full replicated/control-plane path.

## Bare-metal single-node demo (no OrbStack)

`scripts/demo-local-mvp.sh` runs the real spot and perpetual services on one host with the
smallest useful topology: one engine process and one ledger process per product, one symbol
each, no Raft peers and no Kubernetes. It is intended for UI walkthroughs, API experiments and
fast functional checks; it is **not** a production or HA profile.

**What it starts**

| Component | Default address | Notes |
|---|---|---|
| Spot ledger | `127.0.0.1:27800` (Raft `27801`) | one voter, `--wal-sync false` |
| Perp ledger | `127.0.0.1:27900` (Raft `27901`) | one voter, `--wal-sync false` |
| Spot engine | `127.0.0.1:24901` (gRPC `25901`) | BTC/USDT spot, symbol 1 |
| Perp engine | `127.0.0.1:24902` (gRPC `25902`) | BTC/USDT perp, symbol 2 |
| Perp mark | `127.0.0.1:27950` | deterministic mock at 60000 |
| Order BFF | `127.0.0.1:24900` | REST/WS API (`/api/v1/*`) |
| Market data | `127.0.0.1:24980` | optional; both symbols |
| Terminal | `127.0.0.1:24990` | optional Vite dev server |

The script also starts the spot dispatcher/ingestor, perp dispatcher/ingestor, collateral bridge
and the mark trigger worker. The perp funding and liquidator workers are off by default
(`--risk-workers` enables them). Spot ledger target **11** carries the spot target; perp target
**1**, instrument **1** and symbol **2** carry the perp target. Users **1** and **2** are seeded
with **10 BTC** and **1,000,000 USDT** on the spot ledger.

**Prerequisites**

- Rust 1.95+ with `cargo` on `PATH`.
- `curl`, `python3` and a POSIX shell.
- Node/npm only if you use `--terminal` (run `npm install` once in `trading_terminal/`).
- No Docker, OrbStack, Kubernetes, NATS or TDengine is required.
- Ports 24900-24990, 25901-25902 and 27800-27950 must be free; the script refuses to start on a busy port.

**Quick start**

```sh
./scripts/demo-local-mvp.sh
```

The BFF API listens on `http://127.0.0.1:24900` (`/api/v1/*`). Start the browser UI with
`./scripts/demo-local-mvp.sh --terminal` and open <http://127.0.0.1:24990/>. The script prints the
exact URLs and log path when it is ready.

**Smoke mode**

```sh
./scripts/demo-local-mvp.sh --smoke
```

This starts the stack, runs [`scripts/local-stack-smoke.py`](../scripts/local-stack-smoke.py),
prints the steps and exits 0 on success. It covers:

1. spot limit buy/sell fill, engine dispatch and both ledger balances;
2. perp collateral bridge deposit;
3. perp limit and market fills into long/short positions;
4. one funding epoch settlement;
5. a reduce-only close back to flat;
6. a collateral withdrawal back to spot.

`--smoke` skips market data and the terminal unless you add `--market-data` or `--terminal`.
The smoke reads current balances rather than assuming a fresh seed, so it can also run with
`--keep-data` after a stopped stack.

The same checker can run against an already-running stack:

```sh
python3 scripts/local-stack-smoke.py \
  --bff http://127.0.0.1:24900 \
  --perp-cli ./perp_ledger/target/debug/perp-cli \
  --perp-ledger 127.0.0.1:27900
```

**Lowest-resource profile**

```sh
./scripts/demo-local-mvp.sh --no-market-data
```

This runs two engines, two single-voter ledgers, four workers, the bridge, the mark service and
the BFF — no feed service and no UI process. The BFF REST API under `/api/v1/*` and order entry
still work; only the WebSocket book/chart and the React terminal need market data. `--terminal`
is off by default.
See [Resource footprint](#resource-footprint-on-a-laptop) for measured RSS.

**Release binaries**

```sh
./scripts/demo-local-mvp.sh --release
```

Release builds take longer to compile but use less CPU and memory at runtime. Debug builds are
the default because they rebuild quickly during development.

**Trading terminal**

```sh
./scripts/demo-local-mvp.sh --terminal
# open http://127.0.0.1:24990/
```

The script waits for the BFF and for market data to report `/ready`, then starts Vite with
`TERMINAL_MD_UPSTREAM` and `TERMINAL_DESK_UPSTREAM` pointed at this stack. It requires Node.js
18+ (found on `PATH`, or in the Homebrew, volta, asdf or nvm locations) and does not run
`npm install`; the dependencies must already exist. A missing Node or Vite dependency fails
before the stack starts with the path to fix; if Vite exits later, the script prints the tail of
`logs/terminal.log`. The terminal's `/md/info` lists `btcusdt` and `btcusdt-perp`, and the perp
market carries the live mock mark. This bare-metal stack has no TDengine, so `/md/klines`
returns 404; the terminal labels the chart `history 404` and derives bars from live trades
instead, which is expected.

### Spot, perpetual and options simulators

Three lab clients keep the books and tapes moving without manual order entry. They use the same
BFF → ledger → dispatcher → engine → ingestor path as the UI. The spot and perpetual examples run
against the bare-metal stack (`./scripts/demo-local-mvp.sh --terminal`); the options example runs
against the OrbStack QQQ cell. Start the target stack if it is not already running, then run the
simulators in separate terminals. These in-repo Python simulators are bare-metal lab clients and
take explicit `--maker-user`/`--taker-user` flags. The quickstart's external `liquidity-rs` bots use
dedicated accounts instead: `9001` for the spot/perp/delivery makers, `9002` for the trade
simulator and `9003` for the options maker; the trade simulator's stale-order sweep only cancels
`trade-sim-` client ids. Manual traders retain reserved accounts **1–4**, and **user 1** is the clean demo
default in the terminal; **user 2** is boosted for deep manual/options testing (100,000,000 USD and
USDT, 10,000,000 GBP, 1,000 BTC and 10,000 ETH). The quickstart seed funds both users `0–9` and the
bot accounts `9001–9003`.

Spot (fixed reference price; spot has no mark feed):

```sh
python3 scripts/spot-sim.py \
  --bff http://127.0.0.1:24900 \
  --target btcusdt --price 60000 \
  --maker-user 1 --taker-user 2 \
  --levels 6 --spread 10 --step 10 --size 0.001 --trade-every 3
```

Perpetual (the ladder follows the live mock mark; the taker opens, adds and reduces a position):

```sh
python3 scripts/perp-sim.py \
  --bff http://127.0.0.1:24900 \
  --mark-url http://127.0.0.1:24980/ready \
  --symbol btcusdt-perp --target btcusdt-perp --spot-target btcusdt \
  --levels 6 --spread 10 --step 10 --size 0.001 \
  --max-position 0.006 --trade-every 3
```

Open <http://127.0.0.1:24990/> and choose **BTC/USDT Spot** or **BTC/USDT Perp**. The spot
script alternates market buys and sells because spot cannot go short; the perp script cycles a
long/short position and deposits collateral from spot when `--min-collateral` is not met. Both
cancel the maker user's existing orders on their target at startup, so a restart resets the
ladder. Preview either with `--dry-run --once`, or run a single trade with `--once`. Ctrl-C stops
the simulator; the exchange keeps running.

Options (live OrbStack QQQ cell; the ladder follows the pricer mark and the taker alternates a
buy with a reduce-only close):

```sh
python3 scripts/options-sim.py \
  --bff http://orders.match-eu-1.example \
  --target QQQ-261225-630-C \
  --maker-user 1 --taker-user 2 \
  --levels 2 --size 1 --spread 0.20 --step 0.10 \
  --trade-every 2 --requote 3 --burst 2 --max-position 3
```

Separately, the minimal `match-quickstart` lab exposes the read-only daily-chain
preview; it does not need the simulator or a running engine. It resolves the
next dates/strikes/ids from the cell's `spec.listing` block and reports
conflicts. The quickstart now runs the chain live (20 static contracts plus two
daily dates with 21 strikes centered on the live index (42 contracts each; 104 contracts/3 expiries
including the static chain) under `maxProcessesPerPod: 64`, one shard per date), so the
preview is a planner check rather than the deployed state:

```sh
curl -s 'http://127.0.0.1:8099/api/v1/option-ledger-services/quick-options-ledger/plan?anchor=630.35' | jq
./scripts/options-daily-rotation.sh plan   # T/T+1/T+2 preview
./scripts/options-daily-rotation.sh live   # add a date and prove zero restarts
./scripts/options-weekly-rotation-drill.sh status  # weekly chain + cleanup state
./scripts/options-weekly-rotation-drill.sh rotate  # add temp weekly date, close, verify cleanup
curl -s -X POST 'http://127.0.0.1:8099/api/v1/option-ledger-services/quick-options-ledger/chains/261231/close' \
  -H 'Content-Type: application/json' -d '{"confirm":"261231","settlementPrice":"650"}'
```

The endpoint accepts `?nowMs=`, `?anchor=` and `?underlying=` for previews and
never writes. Materialization, readiness/projections, zero-restart pickup and
settlement/retirement (D1–D3) are landed, and D4's live rotation drill is
`scripts/options-daily-rotation.sh` (the D4 section of #56 has the 40-contract/11-expiry
acceptance run). D5 adds weekly cadence (`expiryWeekday`), retired-date slot refill,
administrative chain close cleanup and `scripts/options-weekly-rotation-drill.sh`; the
manager close endpoint stages `OptionExpiry.spec.adminClose` so the expiry worker runs
`AdminCloseContract` (cancel/expire orders, release holds, settle open positions and freezes,
release margin, delist) before the operator drains/removes workers, engine children and generated
CRs/shard while retaining ledger history.

Delivery-futures rotation uses the same staged cleanup. Close one contract through the manager:

```sh
curl -s -X POST 'http://127.0.0.1:8099/api/v1/delivery-ledger-services/delivery-btc/contracts/9001/close' \
  -H 'Content-Type: application/json' \
  -d '{"confirm":"9001","settlementPrice":"47250.0","reason":"delivery rotation drill"}'
```

The manager records `adminClose`/`adminClosePrice` on the binding and appends the contract to
`spec.retiredContracts`. `delivery-expiry` runs the atomic `AdminCloseContract` path (expire every
working order, cancel pending conditionals, release holds and isolated margin, settle open
positions, delist), and `delivery-mark`/`delivery-ledger` hot-reload the updated contract metadata
without voter restarts. After the ledger reports `Delisted`, the operator removes the binding
(keeping `retiredContracts` history), disables the generated deployment/route, waits for workers,
BFF `delivery-targets.json`, `MarketDataRegistration`s and engine children to drain through the
60 s grace window, then deletes the generated CRs; ledger settlement records and the tombstoned
`LiveContract` remain as history. Newly rotated contracts use `workers.startAtOldest: true`
(default, passing `--start-at-oldest` to `delivery-ingestor`) so early fills are ingested from the
oldest retained engine event when no cursor exists.

`--target` accepts a configured BFF target id (`qqq-630c`), the contract symbol
(`QQQ-261225-630-C`), or a strike alias such as `qqq-500c`; the symbol and
alias forms are resolved through `/api/v1/backends` and the chain. The maker
adds a small random jitter and a bounded random walk around the mark
(`--jitter`/`--drift`), and the taker builds inventory up to `--max-position`
before selling it down, so the tape prints runs of buys and sells. Open
<http://terminal.match-eu-1.example/?underlying=QQQ&expiry=1798156800000&view=options&contract=47&tab=chart>
and select **Chart & book** to see the live ladder and tape. The options simulator tops up option
collateral from the user's spot USD through the BFF wallet transfer when `--min-collateral` or the
next buy premium is not covered; `--fund 0` disables that. It cancels its maker ladder and flattens
the taker on Ctrl-C. Preview with `--dry-run --once`, or run one complete buy/sell cycle with
`--once`.

### Resource footprint on a laptop

The demo is also the quickest way to see the runtime envelope. On an Apple-silicon macOS host
with the debug build, market data, the terminal and both simulators running (2026-12-07):

| Process group | Processes | RSS |
| --- | ---: | ---: |
| Rust engines, ledgers, BFF, market data and workers | 12 | ~257 MiB |
| Spot + perpetual Python simulators | 2 | ~40 MiB |
| Vite dev server + esbuild | 2 | ~130 MiB |

RSS is summed per process within each group; shared library pages are counted in each process, so
the real physical total is lower. `top` sampled the matching and ingestion processes at roughly 1–2% CPU each while the simulators
traded every three seconds; the remaining services were near idle. The 12 Rust processes are the
complete exchange path. There is no JVM, database or container runtime in this profile; the
exchange is native binaries. The Vite process is development tooling only: the deployed terminal
is static files behind nginx.

Reproduce the snapshot:

```sh
# macOS
ps -axo pid=,rss=,pcpu=,command= | \
  grep -E 'matchengine-raft|matchengine-marketdata|ledger|perp-|vite.js|spot-sim|perp-sim' | \
  grep -v grep
top -l 2 -s 1 -n 20 -stats pid,command,cpu,mem

# Linux
top -b -n 2 -d 1 | tail -40
```

Build with `--release` for the smaller production-like profile. The same stack with market data
and no terminal measured about **244 MiB** RSS in debug and about **153 MiB** in release. Treat
these numbers as host- and workload-specific sanity checks, not an SLO.

**Perp risk workers**

```sh
./scripts/demo-local-mvp.sh --risk-workers
```

Adds `perp-funding` (60 s interval, `--settle-on-start`) and `perp-liquidator` (1 s interval,
16 decisions per page). They are optional because the smoke drives funding explicitly and the
demo positions stay healthy at the 60000 mock. The mark worker is always started.

**Liquidation auction and the 100k drill**

`perp-liquidator` submits `StartLiquidationAuction`. When a position crosses its liquidation
price, the ledger creates reduce-only engine ADL orders for profitable counterparties at the
bankruptcy price, plus an insurance-vault backstop order for any residual, before the liquidation
IOC. A matched auction settles at current equity without draining the insurance pool. Inspect the
auction orders and the vault with:

```sh
./perp_ledger/target/debug/perp-cli --perp-addr 127.0.0.1:27900 \
  risk-orders --instrument 1 --limit 32
./perp_ledger/target/debug/perp-cli --perp-addr 127.0.0.1:27900 \
  backstop --asset USDT
./perp_ledger/target/debug/perp-cli --perp-addr 127.0.0.1:27900 \
  liquidations --instrument 1 --mark 45000
```

The liquidator cancels unfilled auction orders after `--risk-order-ttl-ms` (default 60000); tune
`--risk-sweep-ms` for the local stack. To run the 100k-position mass-crash drill and enforce the
published SLO:

```sh
cd perp_ledger
cargo bench --bench positions                     # 100k positions, mixed by default
PERP_MASS_LONG=1 cargo bench --bench positions    # 100k liquidations, no counterparties
PERP_SLO_CHECK=1 cargo bench --bench positions -- --check
```

The published limits are decision p99 ≤ 20 µs and a 100k-position drain ≤ 2 s; override with
`PERP_SLO_DECISION_P99_US` and `PERP_SLO_DRAIN_MS`.

**Ports, data and logs**

All listeners can be overridden with `LOCAL_*` environment variables; run
`./scripts/demo-local-mvp.sh --help` for the full list. The data directory defaults to
`/tmp/matchengine-local-mvp` and is deleted on every start unless `--keep-data` is passed. Logs
are under `<data-dir>/logs/`. `--data-dir DIR` changes both.

```sh
LOCAL_BFF_ADDR=127.0.0.1:25900 \
LOCAL_DATA_DIR=/tmp/matchengine-local-mvp-2 \
  ./scripts/demo-local-mvp.sh
```

`--keep-data` reuses the ledgers and engines from the previous stop. It is useful for a manual
UI session, but a changed symbol config, snapshot version or wire version needs a fresh data
directory. The default (delete on start) avoids stale Raft membership and locked-symbol errors.

**Manual spot flow**

1. Start with `--terminal`, open the terminal at <http://127.0.0.1:24990/>, choose **BTC/USDT Spot**, user `1`, and place `Buy 0.1 BTC @ 60000` (GTC).
2. Switch the user to `2` and place `Sell 0.1 BTC @ 60000`.
3. The fills settle through the spot ledger; the wallet and
   `GET /api/v1/assets?target=btcusdt&user_id=1` show the BTC/USDT movement.

```sh
# Place a spot buy; the response is 202 with an intent_id and status_url.
curl -sS -X POST http://127.0.0.1:24900/api/v1/orders \
  -H 'Content-Type: application/json' -H 'X-Demo-Action: submit' \
  -d '{"side":"Buy","user_id":1,"target":"btcusdt","type":"Limit","tif":"GTC",
       "price":"60000","volume":"0.1","volume_unit":"base",
       "client_order_id":"manual-spot-buy"}'

# Poll the intent until it is open/filled.
curl -sS 'http://127.0.0.1:24900/api/v1/orders/<intent_id>?target=btcusdt'

# Ledger balances for the user.
./ledger/target/debug/ledger-cli --addr 127.0.0.1:27800 account --user 1 --asset USDT
```

The spot target enforces ledger holds. Use base-volume orders and the configured
`Received`/`Quote` fee policy; quote-volume spot orders and a `Base` fee policy are rejected by
the intent path. The script configures BTC/USDT spot with `fee_asset_policy: received`.

**Manual perpetual flow**

1. In the terminal choose **BTC/USDT Perp** and use the wallet's collateral panel to deposit (for
   example 1000 USDT) from spot. Wait for the transfer state `complete`.
2. Place `Buy 0.1 BTC @ 60000` with 10x leverage as user `1`, then `Sell 0.1 BTC @ 60000` as
   user `2`. The positions tab shows the long and short.
3. The mark header, funding countdown and risk cards come from the mock mark service. Use
   **Reduce-only** on the opposite side to close; the positions return to flat.
4. Withdraw part of the collateral and confirm the bridge transfer completes.

```sh
# Deposit spot USDT into perp collateral.
curl -sS -X POST http://127.0.0.1:24900/api/v1/wallet/transfer \
  -H 'Content-Type: application/json' -H 'X-Demo-Action: submit' \
  -d '{"user_id":1,"target":"btcusdt-perp","direction":"deposit",
       "amount":"1000","client_transfer_id":"manual-perp-deposit"}'

# Positions and perp account.
curl -sS 'http://127.0.0.1:24900/api/v1/perp/positions?target=btcusdt-perp&user_id=1'
./perp_ledger/target/debug/perp-cli --perp-addr 127.0.0.1:27900 positions --user 1
```

Perp placements read the mark service before the ledger reservation. If the mark is not yet
published, the BFF returns `503 perp_mark_unavailable`; wait for
`GET http://127.0.0.1:27950/v1/mark/1` to report `healthy: true`.

**Stopping and cleanup**

Press `Ctrl-C` in the script's terminal. The trap stops every child process it started and the
ports are released. If a previous run was force-killed, check for a listener on the configured
port and stop that process before restarting:

```sh
lsof -nP -iTCP:24900 -sTCP:LISTEN
```

The script refuses to start when a port is occupied, so it will not silently attach to a stale
stack.

**What this profile deliberately does not cover**

- **Durability and failover.** The ledgers use one voter with `--wal-sync false`; the engines
  use `RAFT_WAL_FSYNC_MS=0`. A process kill can lose the WAL tail and there is no leader
  election. Use the OrbStack/Kubernetes path for crash, partition and leader-kill drills.
- **HA workers and control plane.** One dispatcher/ingestor per product, no Kubernetes Leases,
  no HPAs, no `PerpLedgerService`, no CRDs and no operator rolls.
- **Multi-symbol routing.** Spot and perp are separate engines and ledgers with one symbol
  each. A second symbol needs another engine/ledger pair or the OrbStack deployment.
- **Market infrastructure.** No NATS, Aeron, TDengine or historical bars. The optional
  market-data service reads the engines' JSONL feeds; the perp mark is a deterministic mock.
- **Production auth/TLS.** The listeners are plaintext and unauthenticated by design.

Use this stack to verify a change quickly, then run the same flow through
`./scripts/operator-acceptance.sh` and the OrbStack recipe for the replicated path.

## OrbStack: full system from scratch

This recipe brings up all five projects on a fresh OrbStack Kubernetes cluster: four-voter engine
shards, the CRD manager/operator, NATS + market-data fan-out, the TDengine historical bar tier and
the React trading terminal. It recreates the `match-eu-1` / `match-control` reference tier, so run it
only on a lab cluster you are willing to reset. The detailed sections below explain each subsystem;
this is the shortest path that ends with a working terminal.

**Prerequisites.** OrbStack with Kubernetes enabled, Docker CLI on the OrbStack context, `kubectl`
on that context, Rust 1.95+ (the CRD/manager CLI commands below), `curl` and `python3` (only for the
optional bar seeding). No registry is needed: OrbStack shares the local Docker image store with its
node, and the manifests use `imagePullPolicy: IfNotPresent`. Keep several GB of disk headroom —
`DiskPressure` image GC removes local-only tags and pods then fall into `ImagePullBackOff`.
`./scripts/publish-images.sh --save` writes versioned `docker save` tarballs in `dist/images/`;
after an image GC, `./scripts/publish-images.sh --load` restores them. For an image supply that
survives a node rebuild, push to a registry with `--registry <host> --push --pin` — `--pin` renders
`k8s_control_plane/overlays/production/images.patch.yaml` from the real repo digests.

### 1. Build the local images

```sh
# Engine + supervisor, with both market-data egress features.
docker build --platform linux/arm64 -f match_engine/docker/k8s.Dockerfile \
  --build-arg CARGO_FEATURES="market-data-nats market-data-aeron" \
  -t matchengine-raft:k8s-nats-arm64-v2 .

# Manager API and operator share one image; the checked-in manifests use this tag.
docker build -f k8s_control_plane/Dockerfile \
  -t matchengine-k8s-control-plane:local k8s_control_plane

# Market-data service with the TDengine history tier.
docker build --platform linux/arm64 \
  -f market_data_system/docker/k8s-history.Dockerfile \
  -t matchengine-marketdata:history-arm64-v25 .

# Pure frontend terminal (own Vite build, no Rust).
docker build --platform linux/arm64 -f trading_terminal/Dockerfile \
  -t matchengine-trading-terminal:arm64-v40 trading_terminal
```

### 2. Namespaces, CRDs and desired state

```sh
kubectl create namespace match-eu-1 --dry-run=client -o yaml | kubectl apply -f -
kubectl create namespace match-control --dry-run=client -o yaml | kubectl apply -f -
kubectl label namespace match-control matching.io/role=control-plane --overwrite

cargo run --manifest-path k8s_control_plane/Cargo.toml --bin k8s-control-plane -- crds \
  | kubectl apply -f -
kubectl apply -f k8s_control_plane/deploy/rbac.yaml

# Write the built-in demo catalog into CRDs. Skip if you already restored your own catalog.
cargo run --manifest-path k8s_control_plane/Cargo.toml --bin k8s-control-plane -- seed \
  > /tmp/match-catalog.json
cargo run --manifest-path k8s_control_plane/Cargo.toml --bin k8s-control-plane -- \
  crd-restore --input /tmp/match-catalog.json --namespace match-eu-1
```

### 3. Manager and operator

The packaged install applies CRDs, RBAC, the manager Deployment/Service/NetworkPolicy, the
operator, the Ingresses and the scheduled backup path as one Kustomize build. The lab overlay
adds the three-pod NATS cluster, the single-dnode TDengine and the terminal; the production overlay swaps
in three-dnode TDengine and digest-pinned images:

```sh
kubectl kustomize --load-restrictor=LoadRestrictionsNone k8s_control_plane/overlays/lab > /tmp/lab.yaml   # inspect
./scripts/install-control-plane.sh --lab                 # apply + wire backup Secrets when env files are given
kubectl -n match-control rollout status deploy/match-manager deploy/match-operator --timeout=180s
kubectl -n match-control get lease match-engine-operator -o jsonpath='{.spec.holderIdentity}{"\n"}'
```

The imperative sequence below is the equivalent fallback when Kustomize is unavailable:

```sh
kubectl -n match-control create deployment match-manager \
  --image=matchengine-k8s-control-plane:local \
  -- /usr/local/bin/k8s-control-plane serve --addr 0.0.0.0:8099
kubectl -n match-control set env deploy/match-manager RUST_LOG=info
kubectl -n match-control expose deployment match-manager --port=8099 --target-port=8099
kubectl -n match-control patch deploy match-manager --type=merge \
  -p '{"spec":{"template":{"spec":{"serviceAccountName":"match-manager","automountServiceAccountToken":true}}}}'
kubectl -n match-control set args deploy/match-manager -- \
  serve --addr 0.0.0.0:8099 --crd --crd-namespace match-eu-1 --no-seed

kubectl apply -f k8s_control_plane/deploy/operator.yaml
kubectl -n match-control rollout status deploy/match-manager deploy/match-operator --timeout=180s
kubectl -n match-control get lease match-engine-operator -o jsonpath='{.spec.holderIdentity}{"\n"}'
```

Check `GET /api/v1/health` reports `"store":"crd"`. Only the Lease holder reconciles; watch
`kubectl -n match-control logs deploy/match-operator -f` while the shards appear.

### 4. Render shards and bootstrap Raft

The operator applies the rendered workloads but each Raft group is bootstrapped exactly once
through `/init`. Follow [Create the catalog and apply shards](#create-the-catalog-and-apply-shards)
for the `manifests` call, the per-process `/init` request and `ConfigureSymbol`. Render every shard
listed by `GET /api/v1/shards`, then confirm the configured Ready pods per shard before continuing.
The OrbStack lab uses `spec.replicas: 3` with `raft.walFsync.mode: every` to save resources;
the production profile defaults to four voters with no/periodic fsync. Voter sizing, quorum and
manual membership commands for both the engine and the ledger are in
[`VOTER_SIZING.md`](./VOTER_SIZING.md).

### 5. Ingress and the local front door

OrbStack has no cloud load balancer, so Ingresses need one class-less nginx controller and a Docker
front door on the Mac's port 80:

```sh
kubectl apply -f k8s_control_plane/deploy/ingress-nginx.yaml
kubectl -n ingress-nginx rollout status deploy/ingress-nginx-controller --timeout=180s
kubectl apply -f k8s_control_plane/deploy/web-ingress.yaml
./scripts/ingress-frontdoor.sh start
curl -s -o /dev/null -w '%{http_code}\n' http://console.match-eu-1.example/
```

See [Reach the demo ingress hosts](#reach-the-demo-ingress-hosts) for host names and caveats.

### 6. Message bus and historical store

```sh
# The clustered NATS StatefulSet replaces the old single-node Deployment. A
# Deployment named nats is not adopted by kubectl apply, so remove it once.
kubectl -n match-eu-1 delete deployment/nats --ignore-not-found
kubectl apply -f k8s_control_plane/deploy/nats.yaml
kubectl -n match-eu-1 rollout status statefulset/nats
kubectl -n match-eu-1 get pods -l app.kubernetes.io/name=nats

# Prove Core failover and R3 JetStream retention. The drill deletes the pod
# hosting the drill stream's leader; the StatefulSet recreates it from its PVC.
./scripts/nats-ha-drill.sh

kubectl apply -f k8s_control_plane/deploy/tdengine.yaml
kubectl -n match-eu-1 rollout status deploy/tdengine

# Workstation access to the REST API through the same OrbStack ingress/front door
kubectl apply -f k8s_control_plane/deploy/tdengine-ingress.yaml
curl -s -u root:taosdata -X POST http://tdengine.match-eu-1.example/rest/sql \
  -d 'SELECT SERVER_VERSION()'
```

The TDengine manifest is the single-dnode lab profile: an 8 Gi `local-path` PVC
with `taosadapter` serving REST directly on 6041 (the documented Service and
NetworkPolicy port). It is not the three-dnode `REPLICA 3` production topology
in [HISTORICAL_BARS.md](./HISTORICAL_BARS.md). On TDengine 3.3.x the lab
`taos.cfg` ConfigMaps set `forceReadConfig 1` so local limits such as
`minReservedMemorySize 1024` override the dnode's persisted mnode copy on every
start. With the default `forceReadConfig 0`, TDengine ignores the file value and
reserves 20% of host memory (~2.4 GiB on the 12 GiB OrbStack VM); when OrbStack
resumes and `MemAvailable` falls below that, every query fails with
`Query memory exhausted` (`0x8000073A`, SQL error `1850`) and `/md/klines`
returns `503 {"error":"store unavailable"}`. `forceReadConfig` was removed in
TDengine 3.4, where the limit must be set with `ALTER DNODE ...` instead.
`k8s_control_plane/deploy/tdengine-ha.yaml` is that production profile: a
three-replica StatefulSet with stable FQDNs, per-dnode `data`/`logs` PVCs, a
PodDisruptionBudget, a market-data-only NetworkPolicy and resource requests.
The manifest exports `TAOS_FQDN` and `TAOS_FIRST_EP` per dnode, sets
`publishNotReadyAddresses` on the headless service so the first node is
resolvable while the others join, and uses a one-shot `tdengine-ha-bootstrap`
Job to create the two follower mnodes. The image
entrypoint needs root to write `/etc/hosts` and `/etc/timezone`; the container drops Linux
capabilities. Copy `tdengine-credentials.yaml.example` to a real Secret, apply it with the
production overlay, and configure `MarketDataService.spec.history` with `--tdengine-replica 3` so
the bar database itself is created with `REPLICA 3`.

After the StatefulSet and bootstrap Job are ready, verify the topology and run the live acceptance
test through a local port-forward:

```sh
kubectl -n match-eu-1 rollout status statefulset/tdengine-ha
kubectl -n match-eu-1 wait --for=condition=complete job/tdengine-ha-bootstrap --timeout=20m
kubectl -n match-eu-1 exec tdengine-ha-0 -c tdengine -- taos -s 'show dnodes; show mnodes;'
kubectl -n match-eu-1 port-forward svc/tdengine 16063:6041 &
TDENGINE_HA_URL=http://127.0.0.1:16063 \
  cargo test --manifest-path market_data_system/Cargo.toml --test history \
  tdengine_replica_three_schema_spans_three_dnodes
```

The test creates a temporary `REPLICA 3`/`VGROUPS 3` database, asserts that every vgroup has three
replicas on three distinct dnodes, writes and reads a bar, then drops the database. Run the normal
`TDENGINE_URL` suite against the same port and `TDENGINE_TZ_URL` against a non-UTC dnode to cover
the short-`KEEP` `410` and UTC `INTERVAL(24h)` checks.

`tdengine-ingress.yaml` exposes only HTTP REST (6041) as `tdengine.match-eu-1.example` using the
class-less ingress-nginx controller and the port-80 front door from step 5 — no `kubectl port-forward`
is needed for workstation tooling. It is **plaintext with the default credentials**: lab only. The
native 6030 protocol is TCP and is not carried by Ingress; in-cluster clients use the ClusterIP.

### 7. Global market-data service with history

Create the terminal-facing service with one feed group per symbol and the `history` block. Adjust the
symbol list to the catalog you seeded in step 2.

```sh
kubectl -n match-eu-1 apply -f - <<'YAML'
apiVersion: matching.io/v1
kind: MarketDataService
metadata:
  name: global-marketdata
  namespace: match-eu-1
spec:
  cell: eu-1
  image: matchengine-marketdata:history-arm64-v24
  replicas: 1
  feedGroups:
    - {name: lab-gbpusd, symbols: [gbpusd], streamBase: 2001}
    - {name: lab-audusd, symbols: [audusd], streamBase: 2001}
    - {name: lab-usdjpy, symbols: [usdjpy], streamBase: 2011}
    - {name: lab-eurgbp, symbols: [eurgbp], streamBase: 2001}
    - {name: lab-nzdusd, symbols: [nzdusd], streamBase: 2011}
    - {name: lab-btcusdt, symbols: [btcusdt], streamBase: 2001}
  transport:
    mode: nats
    natsUrl: nats://nats.match-eu-1.svc.cluster.local:4222
  websocket:
    port: 24804
    ingress: ws-fx-eu-02.match-eu-1.example
    maxConnections: 4096
    maxStreamsPerConnection: 1024
  history:
    url: http://tdengine.match-eu-1.svc.cluster.local:6041
    database: market_bars
    sealLagMs: 1500
    readOnly: true
  release:
    wireVersion: 7
    snapshotVersion: 11
    mixedVersionSafe: false
YAML
kubectl -n match-eu-1 rollout status deploy/global-marketdata --timeout=240s
kubectl -n match-eu-1 get marketdataservice global-marketdata \
  -o jsonpath='{.status.phase} {.status.readyReplicas}/{.status.replicas}{"\n"}'
```

The operator adds the `6041` egress rule and the `--history --history-read-only` args; verify with
`kubectl -n match-eu-1 get deploy global-marketdata -o jsonpath='{.spec.template.spec.containers[0].args}'`.
The global service is a **read-only querier**: it does not tap trades or write bars, so repeated
clients never create duplicate writers. Each per-symbol fast service owns its own bar series; enable
the writer there with the same `history` block and `readOnly: false` (the default). Because every
symbol belongs to exactly one fast feed group, each `bars_*_<symbol>` subtable has one writer:

For a perpetual symbol, add a `perp` feed group and point `markSources` at the NATS subject the
publisher writes, keeping the HTTP `url` as the fallback. The read-only global service then serves
the live `markPrice` stream and `premiumIndex` from the subject while the perp symbol's fast
service (`readOnly: false`) records the durable `price_ticks` rows:

```yaml
  feedGroups:
    # ... one group per symbol ...
    - {name: perp, symbols: [btcusdt-perp], streamBase: 2001}
  markSources:
    - symbol: btcusdt-perp
      instrument: 1
      url: http://perp-btcusdt-mark-1.match-eu-1.svc.cluster.local:7300
      natsSubject: md.eu-1.perp.mark.1
      pollMs: 1000
```

Production writers should set the HA schema explicitly:

```yaml
history:
  url: http://tdengine.match-eu-1.svc.cluster.local:6041
  database: market_bars
  replica: 3
  vgroups: 3
  keepDays: 3650
  autoCreate: false
  sealLagMs: 1500
  readOnly: false
  leasePrefix: historical-bars
  leaseApiCidr: 10.0.0.0/8
  leaseApiPorts: [443, 6443]
```

`autoCreate: false` verifies the operator-managed database, stables, child tables, precision,
`KEEP`, replica/vgroups and schema version without issuing DDL. The TDengine HA NetworkPolicy admits
only pods labelled `matching.io/role: market-data`; the renderer adds that label to history-enabled
services.

```sh
kubectl -n match-eu-1 patch marketdataservice fx-eu-01-marketdata --type merge -p '{
  "spec": {
    "history": {
      "url": "http://tdengine.match-eu-1.svc.cluster.local:6041",
      "database": "market_bars",
      "sealLagMs": 1500,
      "readOnly": false
    }
  }
}'
```

Repeat for the other fast services. Verify the writer pod's args contain `--history` but **not**
`--history-read-only`, and that `/metrics` on the global pod shows no growing
`history_dropped_rows`.

### 8. Trading terminal

```sh
kubectl apply -f k8s_control_plane/deploy/terminal.yaml
# The checked-in DNS_UPSTREAM is lab-specific; use this cluster's kube-dns IP.
KUBEDNS=$(kubectl -n kube-system get svc kube-dns -o jsonpath='{.spec.clusterIP}')
kubectl -n match-eu-1 set env deployment/match-terminal DNS_UPSTREAM="$KUBEDNS"
kubectl -n match-eu-1 rollout status deploy/match-terminal --timeout=180s
```

nginx resolves the two upstreams at request time, so the terminal can start before the BFF.

### 8b. Options cell (QQQ/USD)

The reference options family needs the spot `ledger-ha`, a dedicated
`me-qqq-options` engine shard, the discovery-only `qqq-options-marketdata`
service and the `options-qqq` ledger:

```sh
kubectl apply -f k8s_control_plane/deploy/options-qqq.yaml
./scripts/options-orbstack-smoke.sh
kubectl -n match-eu-1 get option-ledgerservices options-qqq -o yaml
kubectl -n match-eu-1 get marketdataregistrations \
  -l matching.io/option-ledger-service=options-qqq
kubectl -n match-eu-1 get optionexpiries,optionseries
```

The smoke script fails unless the cell reports `Ready`, every contract is
registered, the market-data `/ready` gate passed and the discovery-only
market-data service itself reports `Ready`.

Pause an options cell before destructive maintenance with
`POST /api/v1/option-ledger-services/options-qqq/pause` (which scales voters and
workers to zero); resume with `POST .../resume`. Deleting the cell via
`DELETE /api/v1/option-ledger-services/options-qqq?confirm=options-qqq&acknowledgeBackup=true`
requires the cell to be paused, no order-system target referencing it, and either a
fresh published backup status or the explicit `acknowledgeBackup=true` risk
acknowledgement. The GUI **options** view exposes pause/resume/delete/upgrade/
scale/rollback through the shared guarded-action dialog (typed name, target/
impact/diff, optional reason/approval ID), and spot/perp ledgers plus trading
terminals expose previous-image rollback. The operator status also
carries `DiscoveryRegistered`/`DiscoveryReady`, per-contract
`Trading`/`CloseOnly`/`Expired`/`Settling`/`Settled`/`Delisted` listings and the
`options_contracts_*` counters; Prometheus has `OptionsContractCloseOnly` and
`OptionsContractUnsettled` alongside the ledger alerts.

To exercise the terminal, add the BFF target from
[`order_system/README.md`](../order_system/README.md#options-bff-and-binance-eapiv1-surface)
(`optionsLedgerAddr` = `options-qqq.<namespace>.svc.cluster.local:7400`, engine =
`me-qqq-options-leader.<namespace>.svc.cluster.local:21501`, optional
`marketDataAddr` = `qqq-options-marketdata.<namespace>.svc.cluster.local:24820` and
`marketDataSymbol` = `qqq-options`) and open
`http://terminal.match-eu-1.example/?view=options`. The terminal image proxies the
dedicated options feed at `/mdopt/*`; when it is absent the page polls the public
`/eapi/v1/depth|trades` reads instead. Fund user collateral in the ticket's **Add margin**
panel (or through the spot escrow and options bridge), and publish a risk checkpoint
before a sell (the reference buy ticket only needs the premium hold). The chart/book
tab shows the selected contract's candles and live book/tape; the underlying tab samples
the pricer mark or the replicated risk checkpoint. Below 768 px the ticket opens as a
**Trade** bottom sheet.

A crd-only option backup is:

```sh
cd k8s_control_plane
cargo run --bin k8s-control-plane -- backup options-qqq --kind option-ledger \
  --crd-only --namespace match-eu-1 --out /tmp/options-backup --overwrite
```

A delivery-ledger volume backup uses the same bundle/drill flow with
`--kind delivery-ledger` (selector `app.kubernetes.io/name=match-delivery-ledger`;
snapshot files carry `MRDLVSNAP`, verified through the regular restore-hash drill):

```sh
cd k8s_control_plane
cargo run --bin k8s-control-plane -- backup delivery-btc --kind delivery-ledger \
  --namespace match-eu-1 --out /tmp/delivery-backup --overwrite
cargo run --bin k8s-control-plane -- restore --input /tmp/delivery-backup --drill
```

### 9. Verify end to end

```sh
curl -s http://console.match-eu-1.example/api/v1/health
curl -s -o /dev/null -w '%{http_code}\n' http://orders.match-eu-1.example/health
curl -s -o /dev/null -w '%{http_code}\n' http://terminal.match-eu-1.example/
curl -s -D - 'http://terminal.match-eu-1.example/md/klines?symbol=gbpusd&interval=1s&limit=5' \
  | head -20
kubectl -n match-eu-1 get pods -o wide
```

Open <http://terminal.match-eu-1.example/>. The chart header reads `HISTORY 0` until the writer has
seen trades (or you seed demo bars below); live fills then paint candles from the same rows.

### 10. Optional: seed demo bars for a cold chart

Run the lab seeder through the ingress from step 6. **This drops and recreates `market_bars`.** That
also drops the additive `price_ticks` mark/index history; the market-data writer recreates the table
and resumes recording on the next healthy mark tick.

```sh
TDENGINE_URL=http://tdengine.match-eu-1.example ./scripts/seed-history-lab.py
```

If the ingress/front door is not installed, the equivalent local tunnel is
`kubectl -n match-eu-1 port-forward svc/tdengine 16042:6041` plus
`TDENGINE_URL=http://127.0.0.1:16042`.

The seeder gives each symbol its own lab price scale (GBPUSD ~1.10, AUDUSD ~0.65, USDJPY ~150,
BTCUSDT ~50000) so switching pairs visibly changes the chart. Reload the terminal: the header shows
`HISTORY 500` and the chart seeds from the retained (or newly seeded) TDengine bars, as in
[the screenshot](./trading-terminal-history.png). For the interactive architecture view, open
[the exported Archify diagram](./historical-bars-tdengine.html).

### 11. Tear down

```sh
./scripts/ingress-frontdoor.sh stop
kubectl delete namespace match-eu-1 match-control ingress-nginx --ignore-not-found
```

Deleting `match-eu-1` removes the engine PVCs and the TDengine `emptyDir`; there is no recovery from
this step. Back up first if the lab holds state you care about.

## Start a cluster

### Quick Start with Test Script

The easiest way to see the cluster in action is to run the provided test script:

```shell
./scripts/test-cluster.sh
```

This script builds a four-node cluster on `127.0.0.1:21001-21004` (gRPC Raft on `22001-22004`),
initializes it, adds learners, changes membership, places resting orders and reads the book back
from every node. It uses only `curl` against the HTTP API, showing the request/response flow. It
stores state in `/tmp/matchengine-raft-test-cluster` and clears that directory on start, so reruns
are reproducible; set `RAFT_DATA_DIR` or `--data-dir` to keep state somewhere else (add `--fresh`
to wipe an explicit directory).

Useful options:

```shell
./scripts/test-cluster.sh --nodes 3              # smaller cluster
./scripts/test-cluster.sh --no-fsync              # production no-fsync profile (4+ voters)
./scripts/test-cluster.sh --orders 100            # seed more resting orders
./scripts/test-cluster.sh --release                # build/run target/release/matchengine-raft
./scripts/test-cluster.sh --keep                  # leave the cluster running
./scripts/test-cluster.sh status                  # health/readiness and leader
./scripts/test-cluster.sh stop                    # stop the kept cluster
```

`--no-fsync` unsets `RAFT_WAL_FSYNC_MS`, so the binary requires at least four voters and the script
initializes all nodes in one `/init` call. Without it the script uses `RAFT_WAL_FSYNC_MS=0` (fsync
every append) so clusters with fewer than four nodes remain valid. `--base-port` moves the whole
port range, and `--wait` bounds each readiness step.

### Using the Rust Tests

`cargo test` runs the cluster integration suite; see [Testing](./TESTING.md) for the test matrix.

### Manual Cluster Setup

#### 1. Start Nodes

Start the first node:

```shell
./target/debug/matchengine-raft --id 1 --http-addr 127.0.0.1:21001
```

Start additional nodes (in separate terminals):

```shell
./target/debug/matchengine-raft --id 2 --http-addr 127.0.0.1:21002
./target/debug/matchengine-raft --id 3 --http-addr 127.0.0.1:21003
./target/debug/matchengine-raft --id 4 --http-addr 127.0.0.1:21004
```

Each node listens for gRPC Raft RPCs on `port + 1000` (`22001-22004` here). The HTTP listener is
reserved for the application and management API.

All state is written to `<data-dir>/<instance-prefix>-<id>/`; see
[Per-node data directory](./STORAGE.md#per-node-data-directory).

#### 2. Initialize the Cluster

```shell
curl -X POST -H "Content-Type: application/json" \
  -d '[]' \
  http://127.0.0.1:21001/init
```

`/init` takes a JSON array. An empty array (`[]`) initializes the receiving node as a single-node
cluster; a non-empty array of `[id, "host:port"]` pairs initializes a whole cluster at once.
A bare POST or `{}` is rejected by the deserializer. This initializes node 1 as the leader.

#### 3. Add Learners

```shell
curl -X POST -H "Content-Type: application/json" \
  -d '[2, "127.0.0.1:21002"]' \
  http://127.0.0.1:21001/add-learner

curl -X POST -H "Content-Type: application/json" \
  -d '[3, "127.0.0.1:21003"]' \
  http://127.0.0.1:21001/add-learner

curl -X POST -H "Content-Type: application/json" \
  -d '[4, "127.0.0.1:21004"]' \
  http://127.0.0.1:21001/add-learner
```

#### 4. Change Membership

```shell
curl -X POST -H "Content-Type: application/json" \
  -d '[1, 2, 3, 4]' \
  http://127.0.0.1:21001/change-membership
```

#### 5. Write and Read Orders

Place an order:

```shell
curl -X POST -H "Content-Type: application/json" \
  -d '{"Place":{"order":{"live":"Limit","side":"Buy","price":4000.0,"volume":4.4,"id":1,"sequence":0}}}' \
  http://127.0.0.1:21001/write
```

Read the order book from any node:

```shell
curl -X POST -H "Content-Type: application/json" \
  -d '"orderbook_orders"' \
  http://127.0.0.1:21002/read
```

You should be able to see the order from any node!

### Using the Helper Script

The project also includes `scripts/test.sh` for more convenient cluster management:

```shell
# Start a node
./scripts/test.sh start-node 1

# Initialize node 1 and add the other two as learners
./scripts/test.sh build-cluster 1

# Promote the learners to voters
./scripts/test.sh change-membership

# Check metrics
./scripts/test.sh metrics 1

# Place orders
./scripts/test.sh place-order 1

# Read the sequence counter
./scripts/test.sh get-seq 1

# Clean up (the data directory is renamed, not deleted)
./scripts/test.sh clean
```

`scripts/test.sh` keeps all state under `RAFT_DATA_DIR` (default `/tmp/matchengine-raft`), so
`place-order` results survive `start-node`/`kill` cycles.

## Membership and leadership

Adding a node to a cluster involves 3 steps:

1. **Write the node info** through the Raft protocol to storage
2. **Add as Learner** to let it start receiving replication data from the leader
3. **Change membership** to promote the learner to a full voting member

> **Note**: Raft itself does not store node addresses. This implementation stores node information in the storage layer, and the network layer references the store to lookup target node addresses.

## Kubernetes control plane (OrbStack demo)

The Kubernetes control plane is the standalone manager in `k8s_control_plane` plus the
engine image's supervisor binary. It is a **desired-state writer**, not a Kubernetes controller: it
validates/places symbols, renders manifests, and returns operator steps. The operator (you) still
applies ConfigMaps/workloads and performs PVC operations.

Read [KUBERNETES_CONTROL_PLANE.md](./KUBERNETES_CONTROL_PLANE.md) for the design and
[KUBERNETES_LOCAL_TESTING.md](./KUBERNETES_LOCAL_TESTING.md) for the test tiers. The reference demo
details are in [`k8s_control_plane/README.md`](../k8s_control_plane/README.md).

> This is the local OrbStack reference tier. The manager writes desired state and returns operator
> steps; it is **not** a Kubernetes controller. You still apply ConfigMaps/workloads and perform
> PVC operations. Treat every `delete-storage` step as irreversible.

### Control-plane quick reference

| Task | Manager action | Notes |
|---|---|---|
| List shards | `GET /api/v1/shards` or GUI sidebar | `processes`, `disabledProcesses`, `freeSlots`, phase |
| Shard detail | `GET /api/v1/shards/{shard}` or click the card | deployments, routes, consoles, simulated observation |
| Render manifests | `GET /api/v1/shards/{shard}/manifests?profile=local` | save the List before a drop if you need `kubectl delete -f` |
| Add a symbol | `POST /api/v1/symbols` or **+ symbol** | supervisor is zero-impact; containers may return `409 restart_required` |
| Stop an engine | `POST /api/v1/symbols/{symbol}/shutdown` or **stop** | keeps the deployment record, slot/ports and PVC |
| Start an engine | `POST /api/v1/symbols/{symbol}/start` or **start** | reuses the record/slot/PVC; do not re-run `/init` |
| Drop a shard | `POST /api/v1/shards/{shard}/drop` or **drop shard** | catalog-only; requires every engine stopped; asks `retainStorage`; the operator prunes workloads/PVCs |
| Audit | `GET /api/v1/audit` or the GUI **audit** view | durable append-only JSONL (`--audit-log`); filter by actor/action/target/request/operation/approval/time, page with `limit`/`offset`, export CSV/JSONL/JSON via `GET /api/v1/audit/export`; every mutation and console action is recorded |
| Backup status | `GET /api/v1/backup-status?kind=...&name=...` or the GUI **Backup** column/details modal | shard/spot/perp/options/delivery targets; shows bundle/drill ages, checksum, stale reasons, runbook links and CLI snippets; quickstart has no scheduled backups and shows an explicit not-configured warning |

The GUI is served at `/` (and `/console`). In the OrbStack demo it is published through the
ingress front door:

```sh
open http://console.match-eu-1.example/
```

When the ingress is not installed, port-forward the manager and use `http://localhost:8099/`.

### Safety model and data locations

- One engine process trades one symbol; a shard is four pods sharing a StatefulSet.
- **Supervisor** shards start/stop one child per pod without a pod-template change. **Containers**
  shards cannot add or remove a container without recreating every pod, so the manager returns
  `409 restart_required` unless `allowRestart: true`. The last active engine in a containers shard
  is zero-impact to stop or start.
- A stopped deployment stays in the catalog as `Disabled`. Its slot and ports stay reserved and
  `freeSlots` does not increase; this prevents a new symbol from reusing the data.
- Engine state lives under `/data/<symbol>-<pod>` inside the PVC named `data-<shard>-<pod>`.
  Dropping a shard with `retainStorage: true` keeps those PVCs; `false` deletes them.
- The manager never applies a workload or deletes a PVC. If you lose the catalog before applying
  the returned steps, inspect the cluster and prune by name.

### What runs where

| Component | Namespace | Address / image | Notes |
|---|---|---|---|
| Manager API + GUI | `match-control` | `matchengine-k8s-control-plane:local`, port `8099` | Embedded GUI at `/`; JSON demo at `/data/catalog.json` or CRD mode through the API server |
| Cell operator | `match-control` | same image, `/usr/local/bin/match-operator` | Lease-elected; watches CRDs, applies/prunes workloads, bootstraps/configures Raft, rolls containers one pod at a time, labels leaders and writes status |
| Engine shard | `match-eu-1` | `matchengine-raft:k8s-nonroot` | Four voters; one engine process per symbol |
| Supervisor pod | engine shard pods | `/health`, `/ready`, `/processes` on `9090` | One container per pod; children are one-process engines |
| Engine console | each engine HTTP port | `/console/` | The manager reverse-proxies it; the symbol is the hero label |

The Raft port is always `httpPort + 1000`. A `SymbolShard` is four pods. A supervisor shard hosts
several child processes per pod; containers mode hosts one engine container per symbol.

The reference OrbStack deployment used during validation (2026-11-14):

| Shard | Mode | Symbols / role |
|---|---|---|
| `fx-eu-01` | packed containers | `eurusd`, `gbpusd` |
| `fx-eu-02` | packed containers | `usdjpy`, `audusd` |
| `fx-eu-03` | reserved packed | no workload; safe target for a reserved-shard drop |
| `fx-sup-01` | packed supervisor | `eurgbp`, `nzdusd`; both children run in every pod |
| `me-btcusdt` | dedicated containers | `btcusdt` |

### Build the images

```sh
# Engine + supervisor (must be rebuilt after changes under match_engine/web/console/)
docker build -f match_engine/docker/k8s.Dockerfile -t matchengine-raft:k8s-nonroot .

# Manager API + embedded GUI
docker build -f k8s_control_plane/Dockerfile \
  -t matchengine-k8s-control-plane:local k8s_control_plane

docker images | grep -E 'matchengine-raft|matchengine-k8s-control-plane'
```

OrbStack shares the local Docker image store with its Kubernetes node. Use
`imagePullPolicy: IfNotPresent`; a rebuilt `:local` tag is picked up when the pod is recreated.

### Deploy the manager

```sh
kubectl create namespace match-eu-1 --dry-run=client -o yaml | kubectl apply -f -
kubectl create namespace match-control --dry-run=client -o yaml | kubectl apply -f -
kubectl label namespace match-control matching.io/role=control-plane --overwrite

kubectl -n match-control create deployment match-manager \
  --image=matchengine-k8s-control-plane:local \
  -- /usr/local/bin/k8s-control-plane serve --addr 0.0.0.0:8099
kubectl -n match-control set env deploy/match-manager \
  RUST_LOG=info
kubectl -n match-control expose deployment match-manager --port=8099 --target-port=8099
kubectl -n match-control rollout status deploy/match-manager --timeout=120s
```

Add a writable volume at `/data` and pass `--state /data/catalog.json` for the JSON demo catalog;
the live demo uses an `emptyDir`, so a manager rollout reseeds the 3-shard demo catalog. For
production desired state, use CRD mode instead (see below).

#### CRD mode (recommended for production)

Desired state lives in `matching.io` CRDs and is persisted by the Kubernetes API server; the
manager never connects to etcd directly. Install the CRDs and RBAC first:

```sh
cargo run --manifest-path k8s_control_plane/Cargo.toml -- crds \
  | kubectl apply -f -
kubectl apply -f k8s_control_plane/deploy/rbac.yaml
```

The manager pod must use the `match-manager` ServiceAccount and mount its token. The demo manifest
currently sets `automountServiceAccountToken: false`, so patch it:

```sh
kubectl -n match-control patch deploy match-manager --type=merge \
  -p '{"spec":{"template":{"spec":{"serviceAccountName":"match-manager","automountServiceAccountToken":true}}}}'
```

Run the manager with `--crd --no-seed` for a real cluster. The cache is bootstrapped by listing the
CRDs and then refreshed by one informer per kind:

```sh
kubectl -n match-control set args deploy/match-manager -- \
  serve --addr 0.0.0.0:8099 --crd --crd-namespace match-eu-1 --no-seed
kubectl -n match-control rollout status deploy/match-manager --timeout=120s
```

`GET /api/v1/health` reports `"store":"crd"` in this mode. Status writes use the `/status`
subresource and are rate-limited per object. The reference manifests pass `--audit-log
/data/audit.jsonl` and mount a `1Gi` `match-manager-audit` PVC at `/data`, so audit rows survive
manager restarts/reschedules; the log is fsynced per mutation and never lives in CRDs/etcd. Without
`--audit-log` (CLI demos/tests) audit is in-process only. Engine WAL/snapshot, order-book,
match-event and market-data payloads never go into CRDs/etcd.

#### Deploy the cell operator

The operator is the reconciler that applies/prunes workloads, writes status, and drives engine
bootstrap, configuration and containers-mode rollouts. Install the CRDs and RBAC first, then the
two-replica operator Deployment (Lease handover):

```sh
kubectl apply -f k8s_control_plane/deploy/crds.yaml
kubectl apply -f k8s_control_plane/deploy/rbac.yaml
kubectl apply -f k8s_control_plane/deploy/operator.yaml
kubectl -n match-control rollout status deploy/match-operator --timeout=120s

# Only the Lease holder reconciles.
kubectl -n match-control get lease match-engine-operator \
  -o jsonpath='{.spec.holderIdentity} {.spec.renewTime}{"\n"}'
kubectl -n match-control logs deploy/match-operator --tail=20
```

For a local binary run, use `--namespace` to scope watches/pruning to one namespace and a local
Lease:

```sh
cargo run --manifest-path k8s_control_plane/Cargo.toml --bin match-operator -- \
  --namespace match-eu-1 \
  --lease-namespace match-control --lease-name match-engine-operator \
  --profile local --resync-seconds 10
```

What it reconciles:

- **Apply/prune** the rendered ConfigMap, Services, PDB, NetworkPolicy and StatefulSet. Pruning is
  limited to objects labeled `app.kubernetes.io/managed-by=match-engine-operator`; a shard that
  fails to render is not pruned. Shard PVCs are retained; only orphaned PVCs past the retention
  window are deleted.
- **Leader Service labels** for dedicated shards: the engine-reported leader pod gets
  `matching.io/role=leader`; the other pods lose it. The `<shard>-leader` Service selects that pod.
- **Status/conditions** for `SymbolShard`, `SymbolDeployment`, `TradingSymbol` and `SymbolRoute`,
  from each pod's `/health`: phase, readiness, leader pod/address, applied index/lag and
  `observedGeneration`. `SymbolRoute.status.leaderAddr` is only published when the deployment is
  Ready.

- **Bootstrap/config/membership** — once every pod for a deployment is healthy, run `/init` for an
  empty group, add missing learners, change membership to the desired voters and apply
  `ConfigureSymbol` on the leader. Routes only publish `leaderAddr` after the config matches.
- **Containers rolls** — replace non-running pods first, gate each running-pod deletion on a
  healthy quorum for every process it hosts, and transfer leadership only when the removal is
  already quorum-safe. The operator ServiceAccount needs `pods/delete` in addition to
  list/watch/patch.
- **Retention** — an orphaned shard PVC gets `matching.io/retain-until` (a Unix deadline or
  `manual`). After the deadline the operator deletes it; a returning shard clears the marker.
  Configure with `--retention-seconds` (`0` keeps the manual marker).
- **Migration** — a `SymbolDeployment` with `desiredState: Shadow` and a non-overlapping
  `raftIdOffset` is added to the source leader as a learner; after catch-up the operator changes
  membership, switches the route, activates the target and drains the source. Set route
  `state: Rollback` to reverse. The operator needs `patch`/`update` on the CRs for this.

`--dry-run` logs desired counts without applying, writing status, bootstrapping, rolling or
retention changes.

The manager needs network access to engine pods for the console proxy. The rendered NetworkPolicy
allows HTTP from namespaces labelled `matching.io/role=control-plane`; keep that label if you serve
the GUI from another namespace. It also allows same-cell engine pods to reach each other on all
ports for cross-shard migration.

Open the manager at `http://console.match-eu-1.example/`; the front door is described under
[Reach the demo ingress hosts](#reach-the-demo-ingress-hosts). When the ingress is unavailable,
port-forward `deploy/match-manager` and use `http://localhost:8099/` instead.

When the manager runs on the workstation instead of in the cluster, point the console proxy at
loopback with `cargo run --manifest-path k8s_control_plane/Cargo.toml -- serve
--engine-console-host 127.0.0.1`; ports still come from each deployment's catalog placement.

#### Adopt an existing fleet (brownfield)

Use this when the engines and PVCs already exist and the manager has not yet been switched to CRD
mode. The goal is to reproduce the live placement exactly, adopt the objects, and only then let the
operator change anything. Keep `--retention-seconds 0` until the adoption is verified. Build the
demo binaries once so the commands below resolve:

```sh
cargo build --manifest-path k8s_control_plane/Cargo.toml \
  --bin k8s-control-plane --bin match-operator
```

1. **Back up the live state.** Never start an operator with an empty or incomplete CR catalog:
   live StatefulSets carry `app.kubernetes.io/managed-by=match-engine-operator`, so an empty
   catalog prunes them.

   ```sh
   mkdir -p /tmp/match-adopt
   kubectl -n match-eu-1 get sts,deploy,svc,cm,pdb,networkpolicy,pvc -o yaml \
     > /tmp/match-adopt/fleet.yaml
   kubectl -n match-eu-1 get pvc -o wide > /tmp/match-adopt/pvc.txt
   kubectl -n match-eu-1 get pods -o wide > /tmp/match-adopt/pods-before.txt
   ```

   Capture the data baseline for every symbol (`orderbook_sequence` and `orderbook_orders` on the
   leader or through the manager console proxy). Save the manager's current catalog too:
   `curl -s http://console.match-eu-1.example/api/v1/catalog > /tmp/match-adopt/catalog.json`.

2. **Rebuild and validate the catalog.** Reuse the old manager catalog if it matches the live
   placement; otherwise reconstruct it from the StatefulSets, ConfigMaps and symbol configs. Set
   `raftIdOffset: 0` on existing deployments, clear `status`, and validate:

   ```sh
   k8s-control-plane validate --data /tmp/match-adopt/catalog.json
   k8s-control-plane crd-restore --input /tmp/match-adopt/catalog.json --namespace match-eu-1
   ```

3. **Diff before adopting.** Render the full desired set and compare it with the live objects:

   ```sh
   k8s-control-plane render --data /tmp/match-adopt/catalog.json --all --profile local \
     > /tmp/match-adopt/rendered.json
   kubectl apply --server-side --dry-run=server -f /tmp/match-adopt/rendered.json
   ```

   Expected differences on an older fleet are the operator-owned fields (`--id-offset`,
   supervisor `--max-processes`), the same-cell NetworkPolicy rules, and PVC labels. Existing
   StatefulSets cannot gain labels on `volumeClaimTemplates`; the operator labels PVCs after
   creation instead, so do not add them back to the template. The operator force-applies and takes
   over fields previously owned by `kubectl-client-side-apply`.

4. **Start the operator conservatively.** Use a dedicated Lease name for the first run and
   `--retention-seconds 0`. A dry run first is safe:

   ```sh
   match-operator --namespace match-eu-1 --lease-namespace match-control \
     --lease-name match-engine-operator-adopt --profile local --resync-seconds 10 --dry-run
   ```

   Confirm the desired object count and that no workload is reported for pruning, then start it
   without `--dry-run`. Watch `reconcile complete` and `SymbolShard`/`SymbolDeployment` phases. The
   first apply updates the StatefulSet template; existing pods keep running until a rollout is
   triggered. If an adopted StatefulSet still has client-side list ownership, a container removal
   can fail server-side-apply validation; the operator retries that StatefulSet with a merge patch,
   which replaces the container array cleanly.

5. **Upgrade the image deliberately.** The new template carries `--id-offset`, which the old
   engine binary does not understand. Build and publish an image with `--id-offset` and SIGTERM
   handling, set `shard.spec.image` in the CR, and let the operator roll containers-mode shards one
   pod at a time. Supervisor shards are intentionally skipped by the rollout controller; transfer
   each hosted symbol's leadership first, then delete one supervisor pod at a time.

6. **Verify adoption.** Check that every `SymbolShard`, `SymbolDeployment` and `SymbolRoute` is
   `Ready`, all PVCs are still `Bound` and now carry `matching.io/shard`, and the saved
   `orderbook_sequence`/`orderbook_orders` values are unchanged. Then switch the manager to CRD
   mode (`--crd --no-seed --crd-namespace match-eu-1`) and confirm `"store":"crd"` from
   `/api/v1/health`.

7. **Roll back safely.** Scale the operator to zero before changing the catalog, so deleting or
   editing a CR cannot prune workloads. Restore the backed-up manager catalog and workload YAML
   with `kubectl apply --server-side --force-conflicts`, or set `shard.spec.image` back and let the
   operator roll. PVCs are never deleted by adoption or rollback; only the retention timer deletes
   an orphaned PVC.

### Create the catalog and apply shards

The built-in demo catalog has `fx-eu-01` (packed containers, `eurusd`/`gbpusd`), `fx-eu-02`
(reserved packed, 4 slots), and `me-btcusdt` (dedicated). Create additional supervisor or reserved
shards from the GUI **+ shard** form or the API.

Render one shard through the manager (the API returns a `v1/List` that `kubectl apply -f -`
accepts):

```sh
curl -s 'http://console.match-eu-1.example/api/v1/shards/fx-eu-01/manifests?profile=local' \
  | kubectl apply -f -
```

Repeat for every shard. A reserved shard (containers or supervisor) renders only its ConfigMap,
PDB and NetworkPolicy; no Services, StatefulSet, pods or PVCs materialize until the first symbol
is bound. A shard whose processes are all stopped renders the same minimal set while retaining
its PVCs.

Wait for the pods, then bootstrap each process once. The manager pod has `curl`; the pod FQDNs are
reachable from the control namespace:

```sh
for shard in fx-eu-01 fx-eu-02 fx-sup-01 me-btcusdt; do
  kubectl -n match-eu-1 get pods -l matching.io/shard="$shard"
done

# Example: initialize eurusd on fx-eu-01 port 21001 (repeat per process/port).
kubectl -n match-control exec deploy/match-manager -- \
  curl -s -X POST -H 'content-type: application/json' \
  -d '[[0,"fx-eu-01-0.fx-eu-01-headless.match-eu-1.svc.cluster.local:21001"],[1,"fx-eu-01-1.fx-eu-01-headless.match-eu-1.svc.cluster.local:21001"],[2,"fx-eu-01-2.fx-eu-01-headless.match-eu-1.svc.cluster.local:21001"],[3,"fx-eu-01-3.fx-eu-01-headless.match-eu-1.svc.cluster.local:21001"]]' \
  http://fx-eu-01-0.fx-eu-01-headless.match-eu-1.svc.cluster.local:21001/init
```

Run `/init` exactly once per process. For supervisor shards, each child has its own port and is a
separate four-voter group. Then apply the replicated symbol config through the leader:

```sh
# Find the leader of one process.
kubectl -n match-control exec deploy/match-manager -- \
  curl -s http://fx-eu-01-0.fx-eu-01-headless.match-eu-1.svc.cluster.local:21001/metrics

# Write ConfigureSymbol to the leader.
kubectl -n match-control exec deploy/match-manager -- \
  curl -s -X POST -H 'content-type: application/json' \
  -d '{"ConfigureSymbol":{"config":{"symbol_id":1,"base_asset":{"code":"EUR","class":"fiat","decimals":2},"quote_asset":{"code":"USD","class":"fiat","decimals":2},"price_decimals":5,"price_tick":"0.00001","base_lot":"0.01","fee_asset_policy":"received","stp":"off"}}}' \
  http://fx-eu-01-0.fx-eu-01-headless.match-eu-1.svc.cluster.local:21001/write
```

The exact `ConfigureSymbol` request shape is the engine's `/write` payload; prefer the typed
`provision_symbol` client helper in `src/client.rs` for production tooling. In JSON/offline demo
mode only, `POST /api/v1/shards/{shard}/simulate?scenario=ready` makes the demo GUI's synthesized
route status honest; it does not read the real cluster or change engine state. CRD mode returns
`409 simulate_live_mode` and the GUI hides **Apply simulated status**.

### Verify

```sh
curl -s http://console.match-eu-1.example/api/v1/health
curl -s http://console.match-eu-1.example/api/v1/shards | python3 -m json.tool | head
kubectl -n match-eu-1 get pods -o wide
kubectl -n match-eu-1 get pvc
kubectl -n match-eu-1 get statefulsets

# Supervisor children (one pod shown; inspect all four)
kubectl -n match-eu-1 exec fx-sup-01-0 -- curl -s http://127.0.0.1:9090/processes

# Engine console through the manager proxy (symbol is the large header)
open 'http://console.match-eu-1.example/api/v1/shards/fx-sup-01/processes/eurgbp/pods/0/console/'
```

The console's cluster tab must report four reachable peers. A stopped engine has no console link in
the manager and its proxy returns `409 process_disabled`.

### Reach the demo ingress hosts

The renderer emits one class-less `Ingress` per order-system shard and per market-data service, with
Hosts such as `users-0.orders.match-eu-1.example` and `ws-fx-eu-02.match-eu-1.example`.
`k8s_control_plane/deploy/web-ingress.yaml` adds the control-plane console, the engine-console proxy
and the order-system selector hosts. OrbStack has no cloud provider, so those Ingresses get no
address on their own, and macOS needs root to bind port 80. The local demo therefore installs one
ingress-nginx controller and publishes its ClusterIP through a tiny Docker front door:

```sh
# One class-less controller for every Ingress (demo namespaces included)
kubectl apply -f k8s_control_plane/deploy/ingress-nginx.yaml
kubectl -n ingress-nginx rollout status deploy/ingress-nginx-controller --timeout=180s

# Control-plane console, engine-console origin and order-system selector
kubectl apply -f k8s_control_plane/deploy/web-ingress.yaml

# Publish the controller on the Mac's 127.0.0.1:80 (Docker can bind port 80 without root).
# The script labels ingress-nginx with matching.io/role=gateway so the rendered market-data
# and engine NetworkPolicies admit the controller.
./scripts/ingress-frontdoor.sh start

# The console, shard links and market-data hosts now resolve through OrbStack DNS + the front door
curl -s -o /dev/null -w '%{http_code}\n' http://console.match-eu-1.example/
curl -s -o /dev/null -w '%{http_code}\n' http://orders.match-eu-1.example/health
curl -s -o /dev/null -w '%{http_code}\n' http://ws-fx-eu-02.match-eu-1.example/
```

The static web hosts are:

| Host | What it serves |
|---|---|
| `console.match-eu-1.example` | Control-plane GUI, manager API and the per-pod engine-console proxy. |
| `engine.match-eu-1.example` | Stable engine-console origin. The root redirects to `console.match-eu-1.example/?view=engine`; open a console at `http://engine.match-eu-1.example/api/v1/shards/<shard>/processes/<symbol>/pods/<pod>/console/`. |
| `orders.match-eu-1.example` | The single stateless order BFF API (`/api/v1/*`), load-balanced across all order-system replicas. |
| `users-<n>.orders.match-eu-1.example` | Migration aliases for the former per-shard hosts; they point at the same order BFF. |
| `fast-ws-*.match-eu-1.example`, `ws-fx-eu-02.match-eu-1.example` | Market-data fast/terminal WebSocket hosts. |

The manager and order hosts are still plaintext and unauthenticated in the demo. The `orders` host
needs no user-ID routing: every order-system instance serves every user. A public engine gateway
for `SymbolRoute` leader routing is deferred per `docs/GATEWAY_ROUTING.md` §9.

After the rollout, every Ingress shows the controller ClusterIP in `ADDRESS`:

```sh
kubectl get ingress -A
```

The front door keeps the `Host` header, forwards WebSocket upgrades, reuses upstream HTTP/1.1
keep-alive connections to the controller, and targets the controller Service by ClusterIP, so it
survives controller pod restarts. Re-run `start` after the controller
Service is recreated (its ClusterIP changes); `status` checks the container and the listening port,
and `stop` removes it. If port 80 is already taken, pass another port:
`./scripts/ingress-frontdoor.sh start 8080`.

The minimal `match-quickstart` lab uses the same controller but runs its own multi-port Docker front
door (`match-quickstart-frontdoor`) on loopback ports 8080 (terminal), 8099 (control plane) and
18081 (order BFF); `scripts/quickstart-orbstack.sh` manages it from
`deploy/quickstart/ingress.yaml` and rewrites `Host`/`Origin` per listener.

The quickstart overlay also deploys a lab PostgreSQL read model and one projector per spot ledger
shard (`deploy/quickstart/postgres.yaml`; streams `quick-spot-ledger` and `quick-spot-ledger-1`).
The projectors write committed ledger batches and their checkpoint in one transaction; inspect
progress with `kubectl -n match-quickstart exec deployment/quickstart-postgres -- psql -U
matchengine -d matchengine_projection -c 'select stream, projected_seq from
projector_checkpoint'`. A snapshot resync replaces the current-state tables
(`account_balances`, `holds`, `ledger_orders`, `order_intents`, `dispatch_outbox`) but leaves
`ledger_journal`/`ledger_entries` as the append-only record of received entries, so those tables
can have a sequence gap up to the snapshot sequence until the #38b journal rebuild. The
credentials are lab-only; production uses a real Secret and the #38b–#38e/#39c rebuild, metrics,
reconciliation and failover drills.

The front door publishes only plaintext HTTP. For the local demo, leave a market-data service's
`spec.websocket.tlsSecret` empty; otherwise ingress-nginx redirects HTTP to HTTPS and the front
door does not publish 443. The manager's **web ui** link uses `spec.websocket.ingress` (for example
`http://fast-ws-fx-eu-01.match-eu-1.example/`), falling back to the market-data Service address
only when no ingress is configured.

This is demo plumbing, not a production gateway: it serves plaintext HTTP with no authentication,
TLS termination, rate limits or NetworkPolicy for the public hosts. Use the platform ingress or
gateway for production, and see the P1 public-edge items in `TODO.md`.

### Add a symbol

Add a symbol to a **supervisor** shard with the GUI or:

```sh
curl -s -X POST http://console.match-eu-1.example/api/v1/symbols \
  -H 'content-type: application/json' -d '{
  "shard": "fx-sup-01",
  "symbol": {
    "name": "chfusd", "namespace": "",
    "spec": {
      "symbolId": 8,
      "base": { "code": "CHF", "class": "fiat", "decimals": 2 },
      "quote": { "code": "USD", "class": "fiat", "decimals": 2 },
      "priceDecimals": 5, "priceTick": "0.00001", "baseLot": "0.01",
      "feeAssetPolicy": "received", "stp": "off",
      "owner": "fx-team", "generation": 1
    }
  }
}'
```

Adding to a non-empty **containers** shard returns `409 restart_required`; only pass
`"allowRestart": true` when a one-pod-at-a-time roll is acceptable. The manager allocates the
lowest free slot and `httpBasePort + slot`; rename or migrate the symbol if you need different
placement. A newly added symbol has no leader or ready replica until every pod carries its
container, so the operator exempts it from the Ready/quorum gate during that add roll and
bootstraps the group once all replicas are healthy. A crash-looping new container still stops the
roll; check its logs and the shard's `Progressing` condition before retrying.

For a complete product deployment, add `"product": "spot"` or `"product": "perpetual"` to the
request. The symbol must be placed on a dedicated single-symbol shard or a packed supervisor
shard. The manager then binds the
cell's non-paused market-data service feed (and, for perpetuals, the mark source), appends a spot
`LedgerService` target or a `PerpLedgerService` market, and adds the corresponding `OrderSystem`
target. Optional selectors are `ledgerService`, `perpLedgerService` and `orderSystems` (default:
every non-paused `OrderSystem` in the cell). The operator materializes the engine and, for each
perpetual market, its mark/index Service, funding and liquidator workers.

### Stop and start an engine

```sh
# Graceful stop: keep the record, slot and PVC.
curl -s -X POST http://console.match-eu-1.example/api/v1/symbols/chfusd/shutdown \
  -H 'content-type: application/json' -d '{}'

# Re-enable from the retained data; no /init or ConfigureSymbol.
curl -s -X POST http://console.match-eu-1.example/api/v1/symbols/chfusd/start \
  -H 'content-type: application/json' -d '{}'
```

The manager sets `SymbolDeployment.spec.desiredState` and `SymbolRoute.spec.state` to
`Disabled`/`Active` and returns operator steps. In supervisor mode, apply only the updated
ConfigMap so the supervisor stops/starts that child without touching the other PIDs:

```sh
SHARD=fx-sup-01
curl -s "http://console.match-eu-1.example/api/v1/shards/$SHARD/manifests?profile=local" > "/tmp/$SHARD-manifests.json"
python3 - "$SHARD" <<'PY'
import json, sys
shard = sys.argv[1]
items = json.load(open(f"/tmp/{shard}-manifests.json"))["items"]
items = [item for item in items if item["kind"] == "ConfigMap"]
json.dump({"apiVersion": "v1", "kind": "List", "items": items},
          open(f"/tmp/{shard}-configmap.json", "w"))
PY
kubectl apply -f "/tmp/$SHARD-configmap.json"
```

Wait for the supervisor to read the mounted file (kubelet propagation can take up to a minute) and
verify that only the intended child changed:

```sh
for pod in 0 1 2 3; do
  echo "fx-sup-01-$pod"
  kubectl -n match-eu-1 exec "fx-sup-01-$pod" -- curl -s http://127.0.0.1:9090/processes
done
```

`desired` should list only the active children; the unaffected child keeps its PID and `restarts`
stays `0`. After a start, wait for `/ready`, `GET /read symbol_id` and the console cluster tab
(4/4 peers) before publishing the route. If the data directory was deleted, the engine must be
initialized and configured from scratch.

In containers mode, `shutdown`/`start` return `409 restart_required` while other engines are active
unless `allowRestart` is set. After the operator applies the rendered StatefulSet change it rolls
one pod at a time: non-running pods are replaced first, a running pod is removed only when every
process on it keeps a healthy quorum, and a leader is transferred only when its removal is already
quorum-safe. Watch the revision and operator actions:

```sh
kubectl -n match-eu-1 get statefulset fx-eu-01 \
  -o jsonpath='{.status.updateRevision} {.status.currentRevision} ready={.status.readyReplicas}{"\n"}'
kubectl -n match-eu-1 get pods -l matching.io/cluster=fx-eu-01 \
  -o custom-columns='NAME:.metadata.name,REV:.metadata.labels.controller-revision-hash,READY:.status.containerStatuses[*].ready'
kubectl -n match-control logs deploy/match-operator --tail=100 | grep -E 'deleted|holding|leadership'
```

A Pending new-revision pod is deleted even while the existing process is below full strength,
because it holds no live engine and otherwise blocks the StatefulSet. Do not raise capacity by
deleting a healthy old pod manually; the quorum gate will wait for the Pending pod to schedule.
The engine handles SIGTERM as PID 1, so pod termination is prompt; an older image without the
handler waits for the full grace period. After all pods show the new revision and both containers
`Ready`, the operator runs `/init` only for an empty Raft group, otherwise the process recovers
from its PVC, and it applies `ConfigureSymbol` only when the observed config differs.

The last active engine in a containers shard is zero-impact to stop or start.

### Migrate a symbol and roll back

`POST /api/v1/symbols/{name}/migrate` creates a shadow `SymbolDeployment` on the target shard
with a non-overlapping `raftIdOffset`; it does not move the route. The operator then adds the
shadow's Raft IDs as learners to the source leader, waits for catch-up, changes membership,
switches the route, activates the shadow and sets the source to `Draining`. Watch:

```sh
kubectl -n match-eu-1 get symboldeployment -o custom-columns='NAME:.metadata.name,STATE:.spec.desiredState,OFFSET:.spec.raftIdOffset,PHASE:.status.phase,LEADER:.status.leaderPod'
kubectl -n match-eu-1 get symbolroute <symbol> -o jsonpath='{.status.phase} {.spec.activeDeploymentRef} {.status.leaderAddr}{"\n"}'
kubectl -n match-control logs deploy/match-operator --tail=100 | grep -E 'migration|learner|membership|cutover|rollback'
```

To roll back before deleting the source PVCs:

```sh
kubectl -n match-eu-1 patch symbolroute <symbol> --type=merge -p '{"spec":{"state":"Rollback"}}'
```

The operator adds the source voters back as learners to the target leader, waits for catch-up,
switches the route back, reactivates the source and disables the target. The source PVCs are the
copy that lets this reverse path work.

### Upgrade a shard image (compatible release)

Use the manager **upgrade** tab's **Upgrade** button, or the API, to write a new image and
release to one `SymbolShard`. The operator does the rollout; do not patch the StatefulSet directly.
The **preview plan** tab is read-only and defaults to the live observation: pods/leaders,
running images, engine probe ready/config/voters state, market-data `/ready` symbol feeds and the
latest backup timestamp. Synthetic scenarios are a secondary simulator labeled `simulated`.
**Dry-run change diff** shows the candidate CR and manifest diff plus the post-change live plan
without applying anything; the API is `POST /api/v1/dry-run` (`kind`, `name`, `action`, candidate
spec/patch/image or replicas).

The **Target image** dropdown lists engine images already cached on a Kubernetes node and images
used by running engine pods, with tags, short digests, `● running here` and `◆ configured`
markers. Picking one fills the digest-pinned reference; an image that is not cached can still be
typed into the collapsed **Custom image reference** field. `GET /api/v1/images?shard=<name>`
returns the same inventory, and
falls back to catalog references with a `warning` when the manager cannot list nodes or pods. The
manager only reads nodes and engine-labeled pods (`deploy/rbac.yaml`); it never mutates workloads.

```sh
curl -s -X POST http://console.match-eu-1.example/api/v1/shards/fx-eu-01/upgrade \
  -H 'content-type: application/json' \
  -d '{"image":"matchengine-raft@sha256:<digest>",
       "release":{"wireVersion":7,"snapshotVersion":11,"mixedVersionSafe":false}}'
```

The image must be digest-pinned. The endpoint returns `changed:false` when the shard already has
that image and release. It refuses to write when:

- the target release is incompatible with the current `spec.release`
  (`409 release_incompatible`);
- a `SymbolDeployment` in the shard pins its own `spec.image`
  (`409 deployment_image_override`);
- the shard is paused (`409 shard_paused`) or the mutated catalog fails validation (`422`).

After a successful write, watch progress and the safety gates:

```sh
kubectl -n match-eu-1 get symbolshard fx-eu-01 \
  -o jsonpath='{.status.phase}{" "}{.status.rollout}{"\n"}'
kubectl -n match-eu-1 get symbolshard fx-eu-01 \
  -o jsonpath='{.status.releaseBlock}{" | "}{.status.capacityBlock}{"\n"}'
kubectl -n match-eu-1 get pods -l matching.io/cluster=fx-eu-01 \
  -o custom-columns='NAME:.metadata.name,IMAGE:.spec.containers[0].image,READY:.status.containerStatuses[*].ready'
```

The operator applies the new template and replaces pods one at a time, transferring a leader only
when the removal is already quorum-safe and waiting for all active engines on the replacement pod.
It also waits for an in-flight pod to finish terminating and for its replacement to become `Ready`
before deleting the next outdated pod, so a terminating pod cannot be counted as spare quorum. The
roll trigger is the pod revision/image comparison, not `status.currentRevision`: with
`updateStrategy: OnDelete` the StatefulSet controller can briefly report `currentRevision` equal to
`updateRevision` while every pod still runs the old template.
While pods are being replaced the shard reports `phase: Progressing`; when every pod is updated and
ready it returns to `Ready` with `Progressing=False/Settled`.
A blocked roll leaves the pods untouched: `ReleaseCompatible=False` means the live pods report a
different wire/snapshot release than the target, and `CapacityAvailable=False` means the rendered
requests do not fit the nodes. Fix the metadata or free capacity; the next reconcile retries.
Same-version rollouts and same-version image changes are not blocked.

### Incompatible image upgrade (stop-the-world)

When an image change would cross the wire or snapshot version, the operator does **not** roll pods.
It writes `SymbolShard.status.releaseBlock` with `reason: stop_the_world_required` (or
`release_metadata_missing`/`mixed_release`) and leaves `ReleaseCompatible=False`. Do not delete
pods manually while old and new versions are mixed. A fleet adopted before release annotations
existed should first apply the same image with the new template (a metadata-only roll) so pods
record their wire/snapshot versions; then change the image/release.

1. Back up the CR catalog and take a volume-group snapshot of the shard's four PVCs.
2. Disable the affected `SymbolRoute`s at the gateway. Stop every symbol in the shard, or scale the
   StatefulSet to zero after disabling the routes, so no old-version process remains. A
   containers-mode shard is pruned with its last active symbol; a supervisor-mode shard keeps its
   supervisor pods, so scale that StatefulSet to zero explicitly. Scaling the operator to zero for
   the swap window keeps it from reconciling a half-stopped fleet; restore it before starting the
   symbols.
3. Patch `spec.image` and `spec.release` together on the `SymbolShard`:
   ```sh
   kubectl -n match-eu-1 patch symbolshard <shard> --type=merge \
     -p '{"spec":{"image":"<new-image>@sha256:<digest>","release":{"wireVersion":8,"snapshotVersion":12,"mixedVersionSafe":false}}}'
   ```
4. Recreate the StatefulSet (or start the symbols) so every pod starts with the new release at
   once. The engines recover their own WAL/snapshot and rejoin the same four-voter group.
5. Verify `/ready`, a leader, the applied index and the order book; then re-enable the routes.

The block clears on the next reconcile once the shard has one consistent release and no pending
image change. `mixedVersionSafe` is only valid when the target image explicitly supports mixed
peers; do not use it to bypass a real format change.

### Operator acceptance harness

`scripts/operator-acceptance.sh` is the repeatable end-to-end check for the control plane. It
creates its own `acc-*` shards in `match-eu-1`, drives the manager API and verifies the live
Kubernetes objects and engine APIs; it never trusts the manager's simulated observation and never
touches the demo fleet. Everything it creates is removed on exit unless `--keep` is given.

```sh
# Full matrix (about 15 minutes against the single-node OrbStack cluster).
./scripts/operator-acceptance.sh

# One or more phases.
./scripts/operator-acceptance.sh run --phases containers,leader,roll
./scripts/operator-acceptance.sh run --phases supervisor --keep
# Direct NATS market data (about 5 minutes; requires the three-pod deploy/nats.yaml).
./scripts/operator-acceptance.sh run --phases containers,nats

# Read-only template checks against existing shards (containers, supervisor,
# reserved) plus the order-system Deployments/HPAs.
./scripts/operator-acceptance.sh render

# Remove acceptance CRs, workloads and retained PVCs.
./scripts/operator-acceptance.sh cleanup
```

The harness sizes acceptance processes at 32Mi/25m so the matrix fits beside the demo fleet on a
single-node lab; the limits stay at 512Mi/500m. Cleanup also removes the acceptance feed groups the
manager adds to every existing MarketDataService. The NATS phase uses a Service port-forward for its
HTTP checks, so it works with distroless/history market-data images that do not include `curl`.
`.github/workflows/operator-acceptance.yml` runs `render` and the full matrix nightly on a
self-hosted OrbStack runner.

Phases and evidence:

| Phase | What it proves |
|---|---|
| `containers` | Reserved then containers render shape (StatefulSet, headless service, PDB, NetworkPolicy, ConfigMap), pod-FQDN bind/ports/ID offset, readiness, `/health`, `/read` and the first `/write`. |
| `leader` | The console transfer action moves leadership to a named voter; every node reports the new leader; the sequence and book are identical on the new leader. |
| `roll` | The digest-pinned reference from `/api/v1/images?shard=` rolls every pod; replacements are one at a time, ready pods never fall below quorum, the manager reports 0/33/66/100, the operator logs one deletion per pod and transfers leadership when needed; rolling back to the tag repeats the checks. The book survives both rolls. |
| `stopstart` | Shutdown disables the route, removes the StatefulSet and pods but keeps the PVCs (UIDs unchanged); start recreates the StatefulSet from the same PVCs and the sequence/book survive. |
| `supervisor` | The supervisor ConfigMap/`--max-processes` template; adding a second symbol updates `processes.json` and starts a child without restarting the first (PID continuity); stopping/restarting the second child leaves the first serving; the second child recovers its retained order. |
| `reserved` | A reserved supervisor shard renders only ConfigMap/PDB/NetworkPolicy, reports `Reserved`, creates no StatefulSet/Services/pods/PVCs, and drops with `mode: reserved`, no `pvcs` and no storage-retention step. |
| `migration` | A shadow deployment uses `raftIdOffset = source offset + replicas`; the route transitions `Shadow → Cutover → Active`, the source drains, the target serves the same sequence/book and accepts a new write; patching `state: Rollback` restores the source voters, both orders and the post-cutover write, and disables the target. |
| `adoption` | With the operator scaled to zero, the rendered manifests are applied by hand; after scaling the operator up it bootstraps the group without recreating the StatefulSet, PVCs or pods (UIDs compared) and the engine is usable. |
| `nats` | Requires the three-pod NATS StatefulSet, creates an acceptance-only `MarketDataService` with `transport.mode: nats`, proves the shard rolls onto `--market-data-nats-*`, the canonical `md.<cell>.<feed-group>` subject and sink=`nats`, the service is FeedReady and `/ready` 200, restarts the market-data pod, then fails every original NATS pod once and proves the source generation/snapshot/readiness recover. |

`render` also asserts the order-system render: one Deployment/Service/PDB/HPA for the whole
`OrderSystem`, a base-host Ingress plus per-shard alias Ingresses, a one-replica HPA floor with a
70% CPU target, `maxUnavailable: 0` with one surge pod, and no `spec.replicas` in the rendered
Deployment (the HPA owns it). It checks the live HPAs keep
their one-replica floor as well.

The harness starts a manager port-forward on `18099` when the manager is not already reachable; use
`--manager URL`, `--namespace`, `--control-namespace`, `--operator`, `--prefix`, `--base-port`,
`--image`, `--marketdata-image`, `--nats-url`, `--timeout` and `--roll-timeout` to point it
elsewhere. `--phases` accepts
`containers,leader,roll,stopstart,supervisor,reserved,migration,adoption,nats`. The default symbol
IDs are 91-95 and the default ports start at 26201, so a run does not collide with the demo fleet;
the `nats` service uses `<base-port>+500` for its WebSocket port. The default engine image is
`matchengine-raft:k8s-nats-arm64-v1` and the default market-data image is
`matchengine-marketdata:aeron-arm64-v7`.

`cleanup` removes every `acc-*` shard, deployment, route, symbol, `MarketDataService`, workload
and retained PVC. The
local operator runs with `--retention-seconds 0`, so an orphaned PVC is marked `manual` instead of
being deleted automatically; the harness deletes the labelled acceptance PVCs explicitly.

The supervisor phase depends on kubelet ConfigMap propagation (up to about a minute per projected
volume update), and each image roll waits for the terminating pod's grace period, so the full run
takes about 15 minutes. The harness has no metrics-server dependency; HPA CPU scaling is verified
separately with `kubectl get hpa -n match-eu-1` after installing
`deploy/metrics-server.yaml` (see [`docs/OBSERVABILITY.md`](./OBSERVABILITY.md)), while CSI volume
snapshots remain a separate validation item.

Latest runs on the OrbStack demo: the original eight phases passed in 889s on `operator-v78`
(2026-11-17), including 0→1→2→3 pod replacement progress with 0/33/66/100 manager percentages in
both roll directions and unchanged StatefulSet/PVC/pod UIDs during adoption. The new
`containers,nats` pair passed in 248s on `operator-v82` (2026-11-18), including a market-data pod
restart and re-subscribe.

### Market-data service

`MarketDataService` is a separate desired-state CRD for the standalone WebSocket fan-out tier. The
operator renders Deployment/Service/PDB/NetworkPolicy/ConfigMap, an Ingress when
`websocket.ingress` is set, and an HPA with a minimum of one replica. Profile A (direct Aeron
multicast) and Profile N (direct NATS) are rendered. A shard-local service sets
`websocket.fastOnly: true`
and serves only `/ws/<symbol>@<stream>`; a global service declares one `feedGroup` per shard with
its own `channel` and keeps the terminal `/ws` and `/stream?streams=...` routes.

A `MarketDataService` follows each symbol's lifecycle. Stopping a symbol through the manager
(`POST /api/v1/symbols/{name}/shutdown`) removes it from every service that declares it, including
the rendered args, ConfigMap and per-symbol status; the rest of the feed stays Ready and a service
whose symbols are all stopped scales to zero. `POST /api/v1/symbols/{name}/start` re-adds the
symbol and rolls the service back up.

```sh
curl -s -X POST http://console.match-eu-1.example/api/v1/market-data-services \
  -H 'content-type: application/json' -d '{
    "name": "me-btcusdt-marketdata",
    "spec": {
      "cell": "eu-1",
      "image": "registry.example.com/matchengine-marketdata@sha256:...",
      "replicas": 2,
      "feedGroups": [{"name": "btc", "symbols": ["btcusdt"], "streamBase": 2001}],
      "transport": {
        "mode": "multicast",
        "channel": "aeron:udp?endpoint=239.1.2.51:24001|interface={pod_ip}|ttl=1"
      },
      "websocket": {"port": 24800, "fastOnly": true,
        "ingress": "fast-ws-me-btcusdt.match-eu-1.example"}
    }
  }'
kubectl -n match-eu-1 get deploy,svc,pdb,networkpolicy | grep marketdata
kubectl -n match-eu-1 get marketdataservice me-btcusdt-marketdata \
  -o jsonpath='{.status.phase} {.status.readyReplicas}/{.status.replicas}{"\n"}'
curl -s http://console.match-eu-1.example/api/v1/market-data-services/me-btcusdt-marketdata/manifests

# Stateless image update: writes desired state, then the operator rolls the Deployment.
curl -s -X POST http://console.match-eu-1.example/api/v1/market-data-services/me-btcusdt-marketdata/upgrade \
  -H 'content-type: application/json' -d '{
    "image": "registry.example.com/matchengine-marketdata@sha256:...",
    "release": {"wireVersion": 7, "snapshotVersion": 11, "mixedVersionSafe": false}
  }'
curl -s 'http://console.match-eu-1.example/api/v1/images?marketDataService=me-btcusdt-marketdata'
```

The upgrade endpoint rejects a paused service and any release whose wire version differs from a
source shard. `release` is optional; omit it to keep the current release and change only the image.
The GUI exposes the same action from the **market data** view in its terminal and fast sub-tabs.

Status conditions: `Available`, `FeedReady`, `ImagePinned` and `ReleaseCompatible`. A service in
`Degraded` with `FeedNotReady` is running but has not seen a snapshot/heartbeat for a symbol; check
the engine's `--market-data-aeron-*` flags, the odd multicast address, `|ttl=1` and the CNI's
multicast forwarding. For a containers-mode shard, the renderer adds those flags automatically when
a `MarketDataService` references the symbol; build the engine image with
`--build-arg CARGO_FEATURES=market-data-aeron` and mount a writable `/dev/shm` (the renderer adds a
memory emptyDir). Supervisor children receive the same flags through `processes.json`. The renderer keeps `interface={pod_ip}` on the engine publication and strips it from the market-data subscriber args so several pods on one node can subscribe to the same group. A `Failed` service means the renderer rejected the desired state (unknown
symbol/deployment, wire-version mismatch or the unimplemented per-pod bridge) — see the operator log.

#### Profile N: direct NATS on OrbStack

When pod multicast is unavailable or the lab flips Aeron subscriber images, switch a
`MarketDataService` to direct NATS instead of Aeron. NATS is a three-pod StatefulSet (Core +
replicated JetStream) with per-pod PVCs; the `nats` ClusterIP is shared infrastructure, not part of
the service:

```sh
kubectl -n match-eu-1 delete deployment/nats --ignore-not-found
kubectl apply -f k8s_control_plane/deploy/nats.yaml
kubectl -n match-eu-1 rollout status statefulset/nats
```

Build the engine with the NATS feature (keep `market-data-aeron` only if other services still use
multicast) and the market-data image as usual:

```sh
docker build --platform linux/arm64 -f match_engine/docker/k8s.Dockerfile \
  --build-arg CARGO_FEATURES="market-data-nats market-data-aeron" \
  -t matchengine-raft:k8s-nats-arm64-v1 .
docker build --platform linux/arm64 -f market_data_system/docker/k8s.Dockerfile \
  -t matchengine-marketdata:aeron-arm64-v7 .
```

The OrbStack lab uses local-only image tags. If the node hits `DiskPressure`, the kubelet image
GC can remove tags that are not currently used by a container; pods then fall into
`ImagePullBackOff` because there is no registry to pull from. Keep `docker system df` and the node's
ephemeral-storage headroom healthy (prune builder cache and old tags), or publish the images to a
local registry before a large rollout.

Switch the CR (the renderer ignores per-group `channel` values in NATS mode):

```sh
kubectl -n match-eu-1 patch marketdataservice global-marketdata --type merge -p '{
  "spec": {
    "image": "matchengine-marketdata:aeron-arm64-v7",
    "transport": {
      "mode": "nats",
      "natsUrl": "nats://nats.match-eu-1.svc.cluster.local:4222"
    }
  }
}'
```

The engine publishes `md.<cell>.<feed-group>.<stream_id>`; the renderer derives the canonical
`feed-group` from the smallest service that covers the symbol, so a fast service and the global
service subscribe to the same subject even when their local group names differ.
`transport.subjectPrefix` overrides the default `md` root. Snapshot requests use
`<prefix>.snapshot.request`; reset snapshots still cover a late or reconnected subscriber, so Core
NATS at-most-once is sufficient. The lab server is plaintext and unauthenticated: add TLS,
credentials, a multi-node NATS cluster and (optionally) JetStream retention before production.

Do not point the market-data tier at the engine's WAL/snapshot PVCs or put feed payloads in CRDs.

### Order systems

`OrderSystem` is a separate CRD for stateless order-entry BFFs. `spec.shards` records inclusive
numeric user ranges as capacity/deployment metadata; `spec.targets` lists engine symbols, and the
one rendered BFF serves every user and every target. The renderer builds one ConfigMap plus one
Deployment/Service/PDB/HPA and a base-host Ingress with per-shard alias Ingresses, with engine HTTP
addresses derived from the symbol deployment's pod-0 headless DNS.

```sh
curl -s -X POST http://console.match-eu-1.example/api/v1/order-systems   -H 'content-type: application/json' -d '{
    "name": "orders",
    "spec": {
      "cell": "eu-1",
      "image": "matchengine-order-system:arm64-v37",
      "replicas": 1,
      "autoscaling": {"minReplicas": 1, "maxReplicas": 2, "targetCpuUtilization": 70},
      "port": 24300,
      "targets": [
        {"symbol": "gbpusd", "label": "GBP/USD"},
        {"symbol": "btcusdt", "label": "BTC/USDT"}
      ],
      "shards": [
        {"name": "users-0", "userIdMin": 0, "userIdMax": 499},
        {"name": "users-1", "userIdMin": 500, "userIdMax": 999}
      ],
      "ingress": "orders.match-eu-1.example"
    }
  }'
kubectl -n match-eu-1 get deploy,svc,pdb,hpa,ingress -l matching.io/order-system=orders
```

The HPA floor is always one replica; `maxReplicas: 0` derives the ceiling from `spec.replicas`.
The running Deployment omits `spec.replicas` so the HPA owns the count, and a paused system scales
to zero and drops its HPA. CPU targets are resolved by `deploy/metrics-server.yaml`; once applied,
the HPAs report `cpu: N%/70%` instead of `<unknown>` and scale. See
[`docs/OBSERVABILITY.md`](./OBSERVABILITY.md) for the metrics-server, Prometheus, Grafana and Loki
install and verification steps.

Roll a new stateless image without touching Raft:

```sh
curl -s 'http://console.match-eu-1.example/api/v1/images?orderSystem=orders'
curl -s -X POST http://console.match-eu-1.example/api/v1/order-systems/orders/upgrade \
  -H 'content-type: application/json' -d '{"image":"matchengine-order-system:arm64-v37"}'
kubectl -n match-eu-1 rollout status deploy/orders
```

The GUI's **upgrade** action opens a picker backed by
`GET /api/v1/images?orderSystem={name}`: it lists node-cached images, images running in an
order-system pod, and catalog references for the order-system repository, with a custom
digest-pinned field for a new reference.

One stateless Deployment rolls with `maxUnavailable: 0` and `maxSurge: 1`; there is no quorum or
leader-transfer gate. Every instance serves every user — the BFF no longer enforces user ranges —
and sets `owner_id` on new orders. The base host `http://<spec.ingress>` serves the one order BFF
API (`https` with `tlsSecret`; the former `users-<n>.<ingress>` hosts remain as aliases). The
manager **order systems** tab lists the capacity ranges, targets, HPA bounds, readiness and the BFF
base URL, and has an **upgrade** action. Order entry happens in the trading terminal; the manager
neither renders an order ticket nor proxies orders, and no user-ID routing gateway is needed. For
the hosts to load in the local demo, install the ingress controller and front door described in
[Reach the demo ingress hosts](#reach-the-demo-ingress-hosts); for example call
`http://orders.match-eu-1.example/api/v1/backends`. If the ingress is not installed, port-forward
the `orders` Service and use `/api/v1/*`.

For a Binance-style full-screen experience, deploy the React trading terminal
(`trading_terminal/`, see its README) with
`kubectl apply -f k8s_control_plane/deploy/terminal.yaml` and open
`http://terminal.match-eu-1.example/`: order book with cumulative depth bars,
trade tape, candlestick chart, an order ticket (limit/market, TIF, post-only,
iceberg, stop trigger, freeze estimate), open orders with cancel/amend and the
fill tape. It is a pure frontend project that proxies the global market-data
feed and the order-system BFF same-origin and never talks to an engine
directly.

### Ledger and spot enforcement

The v1 ledger is one Raft cell managed by the `LedgerService` CRD. The OrbStack lab CR is
`k8s_control_plane/deploy/ledger-service.yaml`: three `ledger-ha` voters on API 7100 / Raft 7101 /
status 7102, one ingestor per `spec.targets` entry reading `EventService.StreamEvents` from
`<shard>-leader` with `--start-at-tail`, and one dispatcher. The operator renders the StatefulSet,
Services, PDB, NetworkPolicy and workers; it rolls stale voters one at a time, followers first.
The dispatcher claims records with a short leader-only lease (`--worker-id`, `--lease-ms`); replicas
may be scaled, and an expired or failed claim is retried with the same deterministic engine id.
Each ingestor target is Lease-guarded: the operator renders one
`coordination.k8s.io/v1` Lease per target (`<cell>-ingestor-<target>`), a per-cell
ServiceAccount/Role/RoleBinding, and one HPA per target Deployment. The HPA owns the Deployment
scale (`minReplicas: 1`, `maxReplicas` from `workers.ingestorMaxReplicas`, default 3; CPU target
`workers.ingestorCpuPercent`, default 70). The Lease holder reads pages and advances the cursor;
standby replicas log `lease held by another worker; paused` and take over after expiry or release.
Check the holders and the HPA:

```sh
kubectl -n match-eu-1 get leases | grep ledger-ha-ingestor
kubectl -n match-eu-1 get hpa | grep ledger-ha-ingestor
```

The CPU-driven scale drill raises the HPA ceiling, burns CPU in the holder, runs a settlement
workload/cross, checks the lease holder/cursor/zero-sum, and restores the original max. The
renderer gives each ingestor `--status-addr 0.0.0.0:<apiPort+3>` (7103 in the lab) with
`prometheus.io/scrape` annotations and an observability NetworkPolicy rule, so the `match-ledger`
Prometheus job scrapes both voters and workers. The ingestor `/metrics` exposes `ledger_ingest_*`
(retry/grace, close-only latch, stall/log suppression/recovery, standby polls, cursor lag and
lease held). Repeated `ledger ingest stalled` warnings are deduplicated to one per
`--stall-log-interval-ms` (default 30 s) with the suppressed count. For the quickstart spot cell:

```sh
NAMESPACE=match-quickstart LEDGER_SERVICE=quick-spot-ledger TARGET=1 \
TARGET_NAME=gbpusd BFF_SERVICE=quick-orders ENGINE_POD=quick-spot-2 \
PRICE=1.25 SPREAD=0.01 STEP=0.01 SIZE=1 ./scripts/ledger-hpa-drill.sh
```

The OrbStack lab also applies `ledger-ha-lab.yaml` for the node/pod CIDR; the base policy has no
broad node CIDR.
`ledger-ha.yaml` remains as a static bootstrap/fallback and must not be applied to a cell already
managed by the `LedgerService` CR. The former single-voter `ledger.yaml` cell has been removed.
Build the image from the repository root (the crate path-depends on `match_engine`); bump the tag
on every rebuild because the pods use `imagePullPolicy: IfNotPresent`:

```sh
docker build --platform linux/arm64 -f ledger/docker/k8s.Dockerfile -t matchengine-ledger:arm64-v44 .
kubectl apply -f k8s_control_plane/deploy/ledger-ha-lab.yaml
kubectl apply -f k8s_control_plane/deploy/ledger-service.yaml
kubectl -n match-eu-1 get ledgerservice ledger-ha
# The operator applies the manifests and deletes one stale voter at a time.
```

Enforcement is opt-in per `OrderSystem` target. `ledgerAddr` is the ledger Service DNS name and
`ledgerTarget` is the stable target id used by the BFF, the ingestor and the dispatcher:

```sh
kubectl -n match-eu-1 get ordersystem orders -o jsonpath='{.spec.targets}' | jq .
kubectl -n match-eu-1 patch ordersystem orders --type=json -p '[
  {"op":"replace","path":"/spec/targets","value":[
    {"symbol":"eurusd","label":"EUR/USD","product":"spot"},
    {"symbol":"btcusdt","label":"BTC/USDT","product":"spot",
     "ledgerAddr":"ledger-ha.match-eu-1.svc.cluster.local:7100","ledgerTarget":11}
  ]}]'
```

The renderer copies both fields into `targets.json` and rejects a half-set pair, a duplicate
`(ledgerAddr, ledgerTarget)` or a non-spot product. A target without `ledgerAddr` keeps the
engine-only path, so enforcement can be rolled out one symbol at a time. The enforced target must
name a symbol on a **dedicated** shard: only those render a `<shard>-leader` Service, and that
Service now also exposes the gRPC listener (`httpPort + 1000`) the ingestor and dispatcher use.
Set `spec.httpWrites: false` on those shards after the BFF/dispatcher migration; the operator
renders `MATCHENGINE_HTTP_WRITES=0`, so the engine's JSON `/write` path returns `403` while
`ConfigureSymbol` remains available. The ingestor's initial gRPC `EventsStatus` lookup retries with
100 ms → 2 s backoff (`--events-status-timeout-ms`, default 10000), so a worker restarted during an
election does not exit.

Seed balances before trading. Asset ids are `blake3(code)[..4]` little-endian and shared by the BFF
and the CLI, so `--asset BTC` and the BFF's `asset_ids` agree:

```sh
kubectl -n match-eu-1 exec ledger-ha-0 -- ledger-cli \
  --addr ledger-ha.match-eu-1.svc.cluster.local:7100 \
  seed --users 0-2 --fund BTC=10 --fund USDT=1000000 \
  --fund GBP=1000000 --fund USD=1000000 --fund EUR=1000000 \
  --fund NZD=1000000 --fund CHF=1000000
kubectl -n match-eu-1 exec ledger-ha-0 -- ledger-cli \
  --addr ledger-ha.match-eu-1.svc.cluster.local:7100 account --user 0 --asset USDT
kubectl -n match-eu-1 exec ledger-ha-0 -- ledger-cli \
  --addr ledger-ha.match-eu-1.svc.cluster.local:7100 cursor --target 13 --engine-id 0
```

The lab assigns one target per desk symbol: 11 btcusdt, 12 eurusd, 13 gbpusd, 14 eurgbp,
15 nzdusd and 16 eurchf. All six are ledger-enforced (`OrderSystem.spec.requireLedger: true`) and
share user/asset balances. Enabling a target on a pre-intent book first requires clearing the
legacy orders:

```sh
python3 scripts/cancel-engine-orders.py \
  --kube-exec fx-eu-01-1:eurusd:192.168.194.16:21001 \
  --kube-exec fx-eu-01-1:gbpusd:192.168.194.16:21002 \
  --kube-exec fx-sup-01-1:supervisor:192.168.194.22:21101
```

Use `--kube-exec` (or point the ingestor at a leader Service) because engine containers bind HTTP
to the pod IP, so a direct `kubectl port-forward pod/...` reaches loopback and is refused.

### Ledger console

The ledger's optional status listener serves `http://ledger.match-eu-1.example/console/` in the
OrbStack lab (Ingress -> the pinned `ledger-ha-console` Service -> pod 0, status port 7102). Without
Ingress, pin a local port to the same Service:

```sh
kubectl -n match-eu-1 port-forward svc/ledger-ha-console 7102:7102
# open http://127.0.0.1:7102/console/
```

The console is read-only except for deliberate actions: transfer leadership (forwarded to the
current leader), local snapshot, local log purge, order-sequence rebind, ledger-hold release and
target close/open. Use rebind only to repair a lost/moved engine sequence and release only when the
engine order is already gone; both are audit-logged in process memory and are not replicated. The
ledger CRD renders the Ingress from `spec.consoleHost`; point it at any host that resolves to the
ingress controller.

### Cursor expiry, close-only and quarantined outbox

An ingestor that hits a fatal page error (expired cursor, overflow, invalid event or unexpected
ledger response) stops without advancing and writes a replicated close-only gate for its target. An
unknown fill sequence is retried for a 5 s bind grace first, because the dispatcher (or the inline
migration path) binds the engine sequence in a separate ledger entry immediately after the engine
write; only a still-unbound fill after the grace is fatal. The dispatcher independently checks each cursor against the engine window
every `--retention-interval-ms` (default 5 s), so a stopped ingestor does not leave the target open.
New `PlaceIntent`/`AmendIntent` calls then fail with `ledger_rejected: target_closed`; cancels still
work. Unbound lifecycle events (`Rested`, `Triggered`, `Rejected`, `Cancelled`, `Expired`,
`Amended`) are ignored; only a fill for an unbound sequence blocks. Check the gate and the gap:

```sh
kubectl -n match-eu-1 exec ledger-ha-0 -- ledger-cli \
  --addr ledger-ha.match-eu-1.svc.cluster.local:7100 cursor --target 13 --engine-id 0
kubectl -n match-eu-1 exec ledger-ha-0 -- curl -s localhost:7102/metrics | \
  grep -E 'ledger_outbox_(pending|quarantined|oldest_lag_seqs)'
kubectl -n match-eu-1 get pods -l app.kubernetes.io/name=ledger -o wide
```

Do **not** reset the cursor or reopen the target until the missing range is reconciled. The engine
event window (`--max-events`, 262,144) has evicted those events, so replaying from the oldest
retained event would silently omit fills. Stop the writers, compare the engine book and the ledger
intents/holds, repair missing sequences with the console `rebind` action, and release or reject
intents that do not exist on the engine. Then reopen and confirm the cursor advances:

```sh
kubectl -n match-eu-1 exec ledger-ha-0 -- ledger-cli \
  --addr ledger-ha.match-eu-1.svc.cluster.local:7100 open-target --target 13
```

**Perp router close-only recovery.** A rejected perp router page does not advance that cell's
cursor: later commands in the same page batch, including the trailing empty cursor command, are
rejected without execution. The target still latches close-only on every cell, so recovery must
resolve the rejection rather than reset a cursor:

1. Inspect the gate on each cell (`perp-cli --perp-addr <cell-api> target-status --target <target>`).
2. Cancel the offending stale open order(s) through the normal cancel route or
   `perp-cli --perp-addr <cell-api> cancel --order-id <id>`, then check that the ledger order is
   terminal. If the engine has already filled it, its cancel response is `order_not_found`; the
   dispatcher's terminal `CancelPerpOrder` settles the stale order. A terminal order still accepts
   the late engine fill, including a reduce-only order, without reopening.
3. Clear the gate on **every** owning cell; each cell has its own replicated gate:
   `perp-cli --perp-addr <cell-api> open-target --target <target> --reason "operator reopen"`.
4. Restart the halted router. It resumes from the minimum persisted cell cursor and replays the
   rejected page. If the underlying order/position mismatch is still present, the page rejects
   again and re-latches close-only; it is never silently skipped.

Rapid successive amends are ordered safely (#45g): `ConfirmAmend` is idempotent, and the ingestor
confirms a pending amend only when the engine's `Amended` event matches its terms. When the
dispatcher/BFF already confirmed that amend or a later one, the ingestor treats the event as
already applied and still binds an engine identity change; it no longer emits `amend_mismatch` or
closes the target. The replay driver's 0.6 s pause after each amend is no longer required (it
remains harmless).

A dispatcher Pending Submit that falls more than `--quarantine-after-seqs` (default 100,000)
sequences behind first asks the engine for its retained `submission:<intent-key>` record. If the
engine still has it, the dispatcher binds the original sequence automatically. Only a definite miss
is quarantined; the order then shows `state: unknown` and its outbox state `quarantined`, with the
hold reserved. Inspect the engine book, then either `rebind` the intent to the engine sequence or
`cancel-intent` to release the hold. Quarantine is a fail-closed boundary for a terminal record
that outlived the engine's bounded submission window, not an automatic resync.

For a backlog of **unbound Submit** quarantines, after confirming the engine has none of them, use
the leader console action; it rejects up to `maxOrders` (1..=10,000) in 128-command batches, releases
the holds and lets the terminal retention cap prune the rejected intents:

```sh
status=http://ledger-ha-0.ledger-ha-headless.match-eu-1.svc.cluster.local:7102
while true; do
  out=$(curl -sS -X POST "$status/console/api/ledger/prune-quarantined" \
    -H 'Content-Type: application/json' -H 'X-Console-Action: 1' \
    -d '{"engineAbsent":true,"maxOrders":10000}')
  echo "$out"
  echo "$out" | grep -q '"remainingUnbound":0' && break
done
```

`ledger_outbox_quarantined_unbound`/`_bound` track progress. Bound Submit/Cancel/Amend quarantines
are deliberately untouched: the engine may hold the order, so they still need per-order
`rebind`/`cancel-intent` reconciliation before the target is reopened.

`seed` reads each account first and deposits only the shortfall, so a re-run converges. The cursor
must advance past the tail the ingestor started at once the first enforced order fills. A `202` from
`POST /api/v1/orders` means the intent is committed but the engine outcome is unknown; poll the
`Location` header (`GET /api/v1/orders/{intent_id}?target=<target>`) until it reports `open`,
`partially_filled`, `filled` or `cancelled`.

The BFF uses ledger-only entry for every target with `ledgerAddr`: it never submits an order to the
engine itself, and the dispatcher is the sole engine writer. `--order-entry inline` is the
migration fallback. The same mutations are available through a borrowed, unsigned Binance-style
`/api/v3/*` subset (`order`, `openOrders`, `account`, `exchangeInfo`, `time`); the demo account is
selected with `userId` and no HMAC signature is checked. It does not call Binance or use Binance
credentials. Query and cancel by `origClientOrderId` derive the ledger intent from the same client
key:

```sh
curl -s -X POST http://127.0.0.1:24300/api/v3/order \
  -d 'symbol=BTCUSDT&side=BUY&type=LIMIT&timeInForce=GTC&quantity=1&price=100&newClientOrderId=demo-1&userId=7'
curl -s 'http://127.0.0.1:24300/api/v3/order?symbol=BTCUSDT&origClientOrderId=demo-1&userId=7'
curl -s -X DELETE 'http://127.0.0.1:24300/api/v3/order?symbol=BTCUSDT&origClientOrderId=demo-1&userId=7'
```

### Event archive and ledger resync

The `events_bridge` archive is the out-of-band repair source for a cursor that has outlived the
engine's retained event window. The manifest deploys one archive per engine target (11–16), each
with its own PVC, cursor and append-only JSONL file:

```sh
docker build --platform linux/arm64 \
  -f match_engine/docker/events_bridge.Dockerfile \
  -t matchengine-events-bridge:arm64-v2 .
kubectl apply -f k8s_control_plane/deploy/event-archives.yaml
kubectl -n match-eu-1 get pods -l app.kubernetes.io/name=match-events-archive -o wide
kubectl -n match-eu-1 exec event-archive-gbpusd-<pod> -- \
  curl -s localhost:9300/metrics
```

The bridge follows the engine leader, fsyncs the JSONL, then advances `--cursor` atomically. Keep
the PVC. One process per engine target is intentional; the archive is at-least-once and deduped by
`event_id`, so a crash may replay one page. Each pod exposes `/metrics`, `/health` and `/ready` on
port `9300`; Prometheus scrapes the `match-events-archive` job and alerts on `up == 0`,
`events_bridge_retention_gap`, cursor lag above 100k log indices and an archive file that stops
growing while the engine tail advances. A restart resumes from the saved cursor; a retention-gap
exit (code 2) requires the resync procedure below.

After a `CursorExpired`/close-only incident, copy the archive into a ledger pod, dry-run it, apply
it, and verify the cursor before reopening:

```sh
kubectl -n match-eu-1 cp event-archive-eurusd-<pod>:/archive/eurusd.jsonl /tmp/eurusd.jsonl
kubectl -n match-eu-1 cp /tmp/eurusd.jsonl ledger-ha-0:/tmp/eurusd.jsonl
kubectl -n match-eu-1 exec ledger-ha-0 -- ledger-cli --addr 127.0.0.1:7100 \
  resync --archive /tmp/eurusd.jsonl --target 12 --engine-id 0 --dry-run
kubectl -n match-eu-1 exec ledger-ha-0 -- ledger-cli --addr 127.0.0.1:7100 \
  resync --archive /tmp/eurusd.jsonl --target 12 --engine-id 0
kubectl -n match-eu-1 exec ledger-ha-0 -- ledger-cli --addr 127.0.0.1:7100 \
  cursor --target 12 --engine-id 0
```

The resync starts at the ledger cursor by default, skips duplicates and events at/before it, and
validates every event exactly like the live ingestor. It stops on the first rejected page. Do not
open the target until the cursor, accounts and engine book reconcile. If the archive itself has a
gap (the bridge was down longer than the engine window), the archive cannot repair it; use another
surviving archive or an operator reconciliation.

### Recover a ledger cell from OOM

The ledger decodes its snapshot and replays the retained WAL tail at startup. A sustained write
flood can exhaust a 512 MiB voter, and all voters then enter `CrashLoopBackOff`/`OOMKilled`, which
the console surfaces as `503` because the pinned console Service has no ready endpoint. Voters
carry a 10-minute `/health` startup probe so the 1 s liveness probe cannot kill a slow replay;
`Raft::new` replays before the status listener binds.

**Operator-level recovery (2026-12-16).** Ledger voters (`LedgerService`,
`PerpLedgerService`, `OptionLedgerService`) are rendered with a safe memory floor of
`requests.memory: 256Mi`, `limits.memory: 1Gi` even if a CR still carries the old
96Mi/384Mi profile. When a voter container reports `OOMKilled`, the operator persists a higher
budget into the CR's `spec.resources` (doubling the limit up to 8Gi, with request at least 1/4 of
the limit) so a later reconcile cannot revert it, then deletes the failed/stale pod even while the
replica set is not fully ready so the replacement starts with the new template. Stale
`CrashLoopBackOff`/failed pods are also recreated once they have restarted twice; a shard
rollout similarly recreates a failed target-revision pod instead of waiting forever for `/ready`.
Patch the CR, not the StatefulSet: the operator intentionally owns `OnDelete` pod replacement.
Manual intervention is only needed when the fed memory reaches the 8Gi ceiling or the replay
legitimately needs more memory.

1. Stop the writers: pause the `OrderSystem` and scale the ledger workers off
   (`spec.workers.ingestor: false`, `dispatcher: false`), or scale the BFF to zero.
2. Raise the voter budget on the CR (`resources.requests.memory`/`limits.memory`; for a large
   snapshot, set it explicitly above the failed limit) and let the operator recreate the voters.
   Do not let workers add entries while they replay.
3. If the retained log still cannot be replayed within the budget, reset the disposable cell:
   pause the `LedgerService` and both workers, scale the operator to zero (so it cannot recreate the
   StatefulSet mid-wipe), delete the StatefulSet and its per-voter `data-<name>-N` PVCs, then scale
   the operator back up. Only ordinal 0 `--init`s; the other two join with empty stores. Wait for
   `3/3` and `/ready` on every voter, restart every order BFF (its cached `last_seq` otherwise
   fails reads with `ledger seq N is below min_seq M`), seed user balances, then re-enable the
   workers with `startAtTail`. Engine books keep their old orders unless they are cleared while
   ingestion is off; the fresh cursors start at the engine tail either way. Only do this for a
   lab/demo cell; it discards committed ledger state.

   ```sh
   kubectl -n match-eu-1 patch ledgerservice ledger-ha --type merge \
     -p '{"spec":{"workers":{"dispatcher":false,"ingestor":false}}}'
   kubectl -n match-control scale deploy/match-operator --replicas=0
   kubectl -n match-eu-1 delete sts ledger-ha --cascade=foreground
   kubectl -n match-eu-1 delete pvc data-ledger-ha-0 data-ledger-ha-1 data-ledger-ha-2
   kubectl -n match-control scale deploy/match-operator --replicas=2
   # wait for 3/3, then seed:
   kubectl -n match-eu-1 exec ledger-ha-0 -- ledger-cli \
     --addr ledger-ha.match-eu-1.svc.cluster.local:7100 \
     seed --users 0-2 --fund BTC=10 --fund USDT=1000000 --fund GBP=1000000 \
     --fund USD=1000000 --fund EUR=1000000 --fund NZD=1000000 --fund CHF=1000000
   kubectl -n match-eu-1 rollout restart deploy/orders
   kubectl -n match-eu-1 patch ledgerservice ledger-ha --type merge \
     -p '{"spec":{"workers":{"dispatcher":true,"ingestor":true}}}'
   ```
4. Check `http://ledger.match-eu-1.example/console/` and `/console/api/node` until `ready` is true
   and `lastAppliedIndex` catches `lastLogIndex`.

`ledger-cli`/the console cannot repair a cell that OOMs during startup; the process must first fit
its snapshot plus WAL tail in memory.

### Retained glibc heap in long-running lab processes

Packed engine children and ledger voters clone and serialize their full state on each snapshot.
After the temporary clones are freed, glibc can keep those pages mapped in its arenas for the
process lifetime; repeated snapshots step RSS up until a 512 MiB packed pod hits its cgroup limit
(killing individual engine children) or the node reaches global OOM. Engine processes and the four
ledger voter binaries now start a 30-second `malloc_trim(0)` task
(`matchengine_service::spawn_glibc_heap_trimmer`), which returns free heap pages to the kernel
without affecting replicated state. The packed `quick-delivery` shard also caps
`spec.quotas.perProcess.maxEvents` at `4096` so four delivery children fit under their 512 MiB
pod limit. Watch `cat /sys/fs/cgroup/memory.events` in a packed pod (`oom_kill` should stay 0)
and `kubectl top nodes` / `MemAvailable` when rolling lab images.

### Ledger HA cells (3 or 5 voters)

The `LedgerService` CRD defaults to three voters on ports 7100/7101/7102 and is the only ledger
cell in the OrbStack lab. The renderer adds one PVC per voter, a PDB `minAvailable: 2`, preferred
anti-affinity/topology spread, a headless Service with `publishNotReadyAddresses`, an API Service
selecting every voter and a NetworkPolicy. Only ordinal 0 bootstraps; a follower's
`ForwardToLeader` response carries the leader's API address and `LedgerClient` re-dials it.
Set `spec.replicas: 5` (or use the static `ledger-ha5.yaml` profile on 7200/7201/7202 with PDB
`minAvailable: 3`) only when two simultaneous voter failures must be tolerated; do not deploy the
five-voter cell in the OrbStack lab, which keeps only the 3-voter cell to save resources. HPA
applies to the stateless API/BFF/clearing tiers only; never scale the ledger StatefulSet directly,
because membership changes are explicit Raft operations. The manager exposes
`GET/POST /api/v1/ledger-services`, detail/manifests/scale/upgrade endpoints and the **ledger** GUI
view; `spec.replicas` is fixed at cell creation (1/3/5), and the scale endpoint is a guarded
no-op for a different voter count because adding or removing voters requires explicit
`add-learner`/`change-membership` operations through `ledger-cli`.

`--status-addr 0.0.0.0:7102` (7202 for the five-voter cell) serves `/health`, `/ready` and
`/metrics`; the kubelet probes are HTTP, so there is no sidecar. `/ready` requires a known leader
and an applied log at least as new as the durable tail.

The StatefulSet uses `OnDelete`, so `kubectl rollout status` does not apply. The pods use
`imagePullPolicy: IfNotPresent`, so rebuild under a **new tag** (v7, v8, ...) rather than reusing
a tag; otherwise a recreated pod keeps the cached image. Apply the manifest, then delete one voter
at a time and wait for its replacement:

```sh
docker build --platform linux/arm64 -f ledger/docker/k8s.Dockerfile -t matchengine-ledger:arm64-v44 .
kubectl apply -f k8s_control_plane/deploy/ledger-ha-lab.yaml
kubectl apply -f k8s_control_plane/deploy/ledger-ha.yaml
kubectl -n match-eu-1 delete pod ledger-ha-2
kubectl -n match-eu-1 wait --for=condition=Ready pod/ledger-ha-2 --timeout=120s
# repeat for -1 and the leader last; check /ready on 7102 after each pod
kubectl -n match-eu-1 exec ledger-ha-0 -- ledger-cli \
  --addr ledger-ha.match-eu-1.svc.cluster.local:7100 \
  seed --users 0-2 --fund BTC=10 --fund USDT=1000000
```

The base NetworkPolicy has no broad node CIDR. The lab overlay (`ledger-ha-lab.yaml`) allows the
OrbStack node/pod CIDR (`192.168.194.0/24`) for kubelet probes and same-node voter traffic; a
production cluster adds its own node/CNI CIDR only if its CNI evaluates kubelet probes against
NetworkPolicy. The base also admits `match-observability` to 7102 for scrapes. Live-validated with a leader pod delete/recreate on its PVC, a direct follower
deposit that redirected to the leader and replicated to all three voters, and a one-at-a-time
`OnDelete` roll that preserved the account. The five-voter cell bootstrapped 5/5 and moved leadership
with `ledger-cli transfer-leader`; isolated-leader election/rejoin is covered by the deterministic
3-voter partition test. Rebuild the
order-system BFF image with the leader-aware ledger client before pointing an `OrderSystem` target's
`ledgerAddr` at this cell.



An orphaned shard PVC is labeled by the renderer and marked with
`matching.io/retain-until` (Unix seconds) or `manual`. The operator deletes it after the configured
window; a shard that reappears before the deadline clears the marker. Inspect and tune with:

```sh
kubectl -n match-eu-1 get pvc -l matching.io/shard=<shard> \
  -o custom-columns='NAME:.metadata.name,UNTIL:.metadata.annotations.matching\\.io/retain-until'
# Operator deployment: --retention-seconds N (0 means mark manual, never auto-delete).
kubectl -n match-control logs deploy/match-operator --tail=100 | grep -E 'retention|deleted PVC'
```

Only PVCs labeled `app.kubernetes.io/managed-by=match-engine-operator` and
`matching.io/shard` participate.

### Drop a shard

Dropping removes the shard, its deployments, and routes that point at them from the **manager
catalog**. Symbols still referenced by a deployment in another shard are kept. Every engine in the
shard must be stopped first; the API returns `409 shard_not_idle` and names the active symbols.

> **Important: the manager does not delete Kubernetes resources.**
> A successful `drop` only removes catalog records. The StatefulSet, pods, Services, ConfigMap,
> PDB and NetworkPolicy remain until the operator prunes them. With `retainStorage: true`, the
> operator marks the orphaned PVCs and deletes them after `--retention-seconds` (or leaves a
> `manual` marker when it is `0`). With `retainStorage: false`, run the returned `delete-storage`
> step immediately. A **reserved** shard that never materialized has no Kubernetes objects to
> clean up; after the catalog 404, there is nothing else to delete.

The expected end state depends on what the shard contained:

| Shard at drop | After the operator applies the steps |
|---|---|
| Reserved (`0` deployments, never materialized) | No StatefulSet/pods/Services/ConfigMap/PDB/NetworkPolicy/PVCs existed; only the catalog record disappears. |
| Materialized, `retainStorage: true` | Workload and shard objects are gone; the four `data-<shard>-0..3` PVCs remain and are marked with a retention deadline. |
| Materialized, `retainStorage: false` | Workload and shard objects are gone; the PVCs/PVs are gone after the explicit `delete-storage` step. This is irreversible. |


#### 1. Save the catalog and manifests

Save these before changing the catalog; after the drop the manager can no longer render the shard:

```sh
SHARD=fx-eu-03

curl -s http://console.match-eu-1.example/api/v1/catalog > /tmp/catalog-before-drop.json
curl -s "http://console.match-eu-1.example/api/v1/shards/$SHARD" > "/tmp/$SHARD-detail.json"
curl -s "http://console.match-eu-1.example/api/v1/shards/$SHARD/manifests?profile=local" \
  > "/tmp/$SHARD-manifests.json"
```

#### 2. Stop every symbol and apply the ConfigMap

```sh
curl -s "http://console.match-eu-1.example/api/v1/shards/$SHARD" \
  | python3 -c 'import json,sys; print("\n".join(d["spec"]["symbolRef"] for d in json.load(sys.stdin)["deployments"]))' \
  | while read -r symbol; do
      echo "stopping $symbol"
      curl -s -X POST "http://console.match-eu-1.example/api/v1/symbols/$symbol/shutdown" \
        -H 'content-type: application/json' -d '{}'
    done
```

Apply the updated ConfigMap as in [Stop and start an engine](#stop-and-start-an-engine), then
verify the shard is idle:

```sh
curl -s "http://console.match-eu-1.example/api/v1/shards/$SHARD" | python3 -c '
import json, sys
d = json.load(sys.stdin)
print("active", d["activeProcesses"], "disabled", d["disabledProcesses"])
print([(x["spec"]["symbolRef"], x["spec"]["desiredState"]) for x in d["deployments"]])
'
```

#### 3. Choose whether to keep storage

The GUI dialog and the API both ask; **keep storage is the default and recommended**:

```sh
# Safe default: prune workloads but retain the PVCs so the shard can be brought up again.
curl -s -X POST "http://console.match-eu-1.example/api/v1/shards/$SHARD/drop" \
  -H 'content-type: application/json' \
  -d '{"retainStorage": true}' | tee "/tmp/$SHARD-drop.json"

# Destructive: delete the PVCs too. There is no in-cluster recovery after this.
curl -s -X POST "http://console.match-eu-1.example/api/v1/shards/$SHARD/drop" \
  -H 'content-type: application/json' \
  -d '{"retainStorage": false}'
```

The response includes `removedDeployments`, `removedRoutes`, `removedSymbols`, the predicted
`pvcs` (`data-<shard>-0..N-1`), and `keep-storage`/`delete-storage` steps. Show it before applying
the destructive steps:

```sh
python3 -m json.tool "/tmp/$SHARD-drop.json"
```

#### 4. Prune the Kubernetes workload

Use the manifests saved before the drop; this deletes the StatefulSet, Services, PDB, NetworkPolicy
and ConfigMap, but not the PVCs:

```sh
kubectl -n match-eu-1 delete -f "/tmp/$SHARD-manifests.json" --ignore-not-found
kubectl -n match-eu-1 get pods,statefulset,service,pdb,networkpolicy,configmap \
  | grep "$SHARD" || true
```

If you chose `retainStorage: false`, delete the PVCs separately and only after confirming the shard
name and the backup situation:

```sh
for pod in 0 1 2 3; do
  kubectl -n match-eu-1 delete pvc "data-$SHARD-$pod"
done
```

Deleting a namespace or all PVCs bypasses the manager's retention choice and is irreversible.

#### 5. Verify

Use this checklist after the drop and after the operator prune:

- [ ] Manager catalog returns `404` for the shard.
- [ ] No StatefulSet, pods, Services, ConfigMap, PDB or NetworkPolicy remains with the shard name.
- [ ] `retainStorage: true`: the `data-<shard>-0..N-1` PVCs still exist (and their PVs are Bound).
- [ ] `retainStorage: false`: no PVC or PV remains for the shard.
- [ ] The remaining StatefulSet/pod/PVC counts match the shards still in the catalog.

```sh
SHARD=fx-eu-03

# Catalog is gone.
curl -s -o /dev/null -w 'catalog HTTP %{http_code}\n' \
  "http://console.match-eu-1.example/api/v1/shards/$SHARD"   # 404
curl -s http://console.match-eu-1.example/api/v1/shards | python3 -m json.tool | head

# Workload objects are pruned.
kubectl -n match-eu-1 get statefulsets,deployments,pods,services,configmaps,pdb,networkpolicy \
  -o name | grep "$SHARD" || echo "no workload objects"

# Storage matches the retainStorage choice.
kubectl -n match-eu-1 get pvc -o name | grep "$SHARD" || echo "no PVCs"
kubectl get pv -o name | grep "$SHARD" || echo "no PVs"

# Remaining resources line up with the remaining catalog shards.
kubectl -n match-eu-1 get statefulsets --no-headers | wc -l
kubectl -n match-eu-1 get pods --no-headers | wc -l
kubectl -n match-eu-1 get pvc --no-headers | wc -l
```

Reference example: dropping reserved `fx-eu-03` with `retainStorage: false` recorded

```text
drop-shard | fx-eu-03 | removed 0 deployment(s), 0 route(s), 0 symbol(s); retainStorage=false
```

and left no `fx-eu-03` object of any kind. The remaining four shards accounted for exactly
4 StatefulSets, 16 pods, 9 Services, 4 shard ConfigMaps, 4 PDBs, 4 NetworkPolicies and 16 Bound
PVCs. Because the shard was reserved, there was no workload to prune; the catalog `404` was the
whole cleanup. For a materialized shard, the same check must show the workload objects gone and the
PVC state matching the storage choice.

### Restore a shard with retained storage

`retainStorage: true` keeps `data-<shard>-<pod>`. To bring the shard back, recreate **the same shard
shape** so the new pods bind the existing PVCs:

1. Confirm the PVCs exist and no old pod still holds them.
2. Recreate the shard with the same name, namespace, replica count, storage class and HTTP base
   port. The safest input is the original `ShardBundle` used to create it, or the `shards.<name>`
   object from `/tmp/catalog-before-drop.json`:

   ```sh
   # A bundle restores the shard plus its symbols, deployments and routes with exact slots/ports.
   curl -s -X POST http://console.match-eu-1.example/api/v1/bundles \
     -H 'content-type: application/json' --data-binary @fx-eu-03.json
   ```

3. Render and apply the manifests; the StatefulSet reuses the `data` claim template and its PVC
   names:

   ```sh
   curl -s "http://console.match-eu-1.example/api/v1/shards/$SHARD/manifests?profile=local" \
     | kubectl apply -f -
   ```

4. Wait for all pods Ready. **Do not run `/init` or re-apply `ConfigureSymbol`** if the retained
   data is intact: each engine opens its WAL/snapshot, rejoins the same four-voter group and
   recovers the applied symbol configuration.
5. Verify `GET /ready`, `POST /read` with `"symbol_id"`, `POST /read` with `"symbol_config"`, and
   the manager console cluster view (4/4 peers). Only then publish the route.

Reuse the original slots, HTTP ports and replica count. Raft membership stores the peer addresses;
a recreated shard on different ports will not rejoin the old group. If a PVC is missing, that
engine's data is gone and it must be initialized and configured from scratch.

### Desired-state persistence and manager restarts

**CRD mode (recommended).** Desired state lives in the `matching.io` CRDs, so a manager rollout or
pod replacement has no catalog to lose: the new pod lists the CRDs and rebuilds its cache from
informers. No PVC is needed for desired state.

Use the backup CLI before upgrades or destructive operations. It writes one self-verifying bundle:
`catalog.json` (CRD desired state), `backup.json` (snapshot names, indexes and checksums),
`SHA256SUMS` (every bundle file) and optionally `etcd.snapshot.db` (an externally produced
`etcdctl snapshot save` file). The tool never connects to etcd directly.

Prerequisites: the CSI snapshot controller and a `VolumeSnapshotClass`; for group mode also the
`VolumeGroupSnapshot` CRDs/controller. Apply `deploy/rbac.yaml` for the `match-backup`
ServiceAccount (or run with an equivalent kubeconfig).

```sh
# One group snapshot per shard, plus the full CRD catalog and an optional etcd snapshot.
cargo run --manifest-path k8s_control_plane/Cargo.toml --bin k8s-control-plane -- \
  backup fx-eu-01 \
  --namespace match-eu-1 \
  --mode volume-group \
  --volume-group-snapshot-class fast-ssd-vg \
  --etcd-snapshot /var/backups/etcd-20261117.db \
  --out /var/backups/fx-eu-01-20261117T120000Z

# Drivers without group snapshots: one VolumeSnapshot per PVC.
cargo run --manifest-path k8s_control_plane/Cargo.toml --bin k8s-control-plane -- \
  backup fx-eu-01 --namespace match-eu-1 --mode volume \
  --volume-snapshot-class csi-snap \
  --out /var/backups/fx-eu-01-20261117T120000Z
```

Verification is on by default: each snapshot is restored into a temporary PVC, every file is hashed
through a short-lived verification pod, and the hashes are recorded in `backup.json`. Use
`--no-verify` only for an emergency; it records no content checksums. `--verify-image` selects the
checksum image (default `busybox:1.36`). In a cluster without CSI snapshot support, `--crd-only`
still writes the checksummed CRD/etcd bundle so desired-state restore and drills work.

Verify an existing bundle without touching the cluster:

```sh
cargo run --manifest-path k8s_control_plane/Cargo.toml --bin k8s-control-plane -- \
  backup-verify --input /var/backups/fx-eu-01-20261117T120000Z
```

Run a restore drill. It restores every snapshot into a temporary PVC, compares the recorded file
hashes, then deletes the temporary claims; it never writes CRDs or touches live PVCs:

```sh
cargo run --manifest-path k8s_control_plane/Cargo.toml --bin k8s-control-plane -- \
  restore --input /var/backups/fx-eu-01-20261117T120000Z --drill
```

Selective CRD restore expands direct dependencies (cell, shard, symbols, deployments, routes,
market-data and order-system references) and merges the selected objects over the current catalog;
it never deletes objects that are absent from the backup. Status fields are not restored.

```sh
cargo run --manifest-path k8s_control_plane/Cargo.toml --bin k8s-control-plane -- \
  restore --input /var/backups/fx-eu-01-20261117T120000Z \
  --shard fx-eu-01 --apply-crds
```

`--cell`, `--symbol`, `--market-data-service` and `--order-system` select narrower scopes. Restore
CRDs first, let the operator materialize workloads, then recover engine PVCs. Volume restore creates
new PVCs with a `restore-` prefix (never overwriting live `data-*` claims), verifies the recorded
hashes and keeps them for the operator cutover:

```sh
cargo run --manifest-path k8s_control_plane/Cargo.toml --bin k8s-control-plane -- \
  restore --input /var/backups/fx-eu-01-20261117T120000Z \
  --restore-volumes --target-namespace match-eu-1
```

A full cluster restore still requires all four PVCs from the same snapshot set, the same node IDs
and a controlled StatefulSet cutover; restoring a subset of voters over newer committed state is
unsupported. The etcd snapshot is checksum-verified and preserved in the bundle, but restoring etcd
is the provider's control-plane procedure, not this tool. Snapshots are crash-consistent; the
reference CLI does not quiesce writes, so drain the gateway route first when a quiesced backup is
required. The output directory is a staging path, not a retention system; use the scheduled path
below to upload, prune and alert. Object storage holds the checksummed bundle and signed drill
records, not the CSI snapshot data; keep the storage backend's snapshot replication in place for
cross-cluster recovery until a logical exporter exists.

### Scheduled backups, retention and signed drills

`deploy/backup.yaml` runs two CronJobs with the `match-backup` ServiceAccount:

- `match-backup` (daily) creates a bundle, verifies it, runs `restore --drill`, signs the drill,
  uploads the bundle and drill through `rclone`, prunes objects older than `BACKUP_RETENTION`, and
  fails if the newest bundle or drill exceeds its age limit.
- `match-backup-status` (hourly) downloads the newest bundle and signed drill and repeats the
  freshness check, so a suspended or broken schedule fails even when the daily Job is not running.

Create the object-storage config and signing key before enabling the schedule:

```sh
kubectl -n match-control create secret generic match-backup-rclone \
  --from-file=rclone.conf="$HOME/.config/rclone/rclone.conf"
openssl rand -out /tmp/match-backup.key 32
kubectl -n match-control create secret generic match-backup-signing-key \
  --from-file=signing.key=/tmp/match-backup.key
kubectl apply -f k8s_control_plane/deploy/rbac.yaml
kubectl apply -f k8s_control_plane/deploy/backup.yaml
kubectl apply -f k8s_control_plane/deploy/backup-alerts.yaml   # Prometheus Operator only
```

On the local lab, `scripts/backup-local-lab.sh` wires the same CronJobs to a shared PVC instead:
rclone treats a plain filesystem path as a local remote, so the create/verify/drill/sign/publish/
retention path runs end to end without object storage. It creates the two Secrets when missing and
patches both CronJobs in place (`--uninstall` reverses it). The PVC is on the same node and cluster
as the data, so it is a demo convenience, not a backup destination.

```sh
scripts/backup-local-lab.sh
kubectl -n match-control create job --from=cronjob/match-backup match-backup-bootstrap
kubectl -n match-control logs job/match-backup-bootstrap -f
```

The lab script also moves the daily schedule to `17 6 * * *` and extends
`startingDeadlineSeconds` to 24h. The production `02:17 UTC` window falls while a
laptop is asleep, and with the default 600-second deadline the controller skips the
missed run entirely — then every hourly status Job fails with `newest backup ... is
stale` (two pods per Job because `backoffLimit: 1` retries once). Clean up those
finished Jobs via `kubectl -n match-control delete job <name>` or
`scripts/cleanup-orbstack.sh --apply`; they are history, not live capacity.

Scope the rclone credential to the backup bucket/prefix; the Jobs only need create, read and
delete permission under that prefix. Edit `match-backup-config` for the target
(`BACKUP_SHARD` = shard/ledger/perp-ledger/option-ledger/delivery-ledger name, `BACKUP_KIND` =
`shard`, `ledger`, `perp-ledger`, `option-ledger` or `delivery-ledger`), namespace, `RCLONE_REMOTE`
(`s3:<bucket>/<prefix>`; the scripts append `/<BACKUP_SHARD>`), retention window (default `720h`)
and age limits. Keep `BACKUP_RETENTION` longer than both age limits so pruning cannot
remove the object the status job is about to check. The manifest defaults to `BACKUP_MODE: crd-only`
because the local lab has no CSI snapshot driver; set `volume` or `volume-group` and the matching
snapshot class when one is available. Rebuild the manager image after pulling this change: the
runtime image now includes `rclone` for the upload steps. `ETCD_SNAPSHOT_FILE` is optional; mount
the producer's file into both Jobs before setting it.

The signing key is a 32-byte HMAC-SHA256 key. Each drill writes `<bundle-id>.drill.json` and
`<bundle-id>.drill.sig`; the signature covers the exact JSON bytes. Signed volume drills require
recorded verification, so a bundle created with `--no-verify` is refused. `backup-status` verifies
the signature, the shard/namespace, the bundle checksums, and both age limits:

```sh
cargo run --manifest-path k8s_control_plane/Cargo.toml --bin k8s-control-plane -- \
  backup-status \
  --bundle-dir /var/backups --drill-dir /var/backups/drills \
  --key /tmp/match-backup.key
```

Rotate the key by replacing the Secret and running the backup Job immediately; drills signed with
the old key are rejected until a new signed drill exists.

Both Jobs publish the verified status to the `match-backup-status` ConfigMap in `match-control`
(`data[<target>]`). The manager serves it through
`GET /api/v1/backup-status?kind=<shard|ledger|perp-ledger|option-ledger|delivery-ledger>&name=<target>` (legacy
`?shard=<name>` still works). The shard **backup** tab and the spot/perpetual/options **Backup**
columns show the latest bundle age/checksum, signed-drill kind/age/signer, age limits and exact
stale reasons; **details** opens the shared modal with the same data, read-only links to
`/api/v1/backup/runbook` (`?doc=recovery` for the Raft recovery guide), and copyable CLI
backup/verify/drill/status commands. The manager is read-only for backup execution and never
triggers Jobs. `not configured` means no record has been published for that target.

The `match-quickstart` overlay deliberately ships without backup CronJobs or a
`match-backup-status` ConfigMap, so quickstart shard/ledger backup views show an explicit
**no verified backup** warning; run the CLI against `--namespace match-quickstart` or adapt
`deploy/backup.yaml` with `BACKUP_KIND`/`BACKUP_SHARD` and `--configmap-namespace match-quickstart`
before relying on it for DR. Stateless market-data/order-system/terminal services have no
per-PVC backup target; their desired-state CRDs are included in every catalog bundle (TDengine
history is backed up separately). The shard detail's backup gate also uses this record, so a
stop-the-world upgrade requires a real verified bundle newer than 24 hours rather than the demo
simulation.

A stale bundle or drill exits non-zero; that is the alert signal. `deploy/backup-alerts.yaml` adds
Prometheus rules for failed Jobs, a 26-hour-old newest bundle, a two-hour-old status check and a
CronJob that has never succeeded. Without Prometheus Operator, alert on failed `match-backup*` Jobs
directly. Bootstrap the first backup and drill manually so the hourly status job has data:

```sh
kubectl -n match-control create job --from=cronjob/match-backup match-backup-bootstrap
kubectl -n match-control logs job/match-backup-bootstrap -f
```

A CRD-only drill verifies the catalog and checksums without a volume snapshot; it is the current
requirement. The CSI volume drill remains blocked on a snapshot-capable cluster.

Audit/action history is not part of CRDs: it lives in the append-only JSONL file named by
`--audit-log` (`CONTROL_PLANE_AUDIT_LOG`). The manager and quickstart manifests mount a dedicated
`1Gi` PVC at `/data` (`match-manager-audit` / `quickstart-manager-audit`) and use
`/data/audit.jsonl`; keep one manager replica writing that file, protect the PVC, and back it up or
ship it externally for retention. Startup replays complete rows, truncates only a torn trailing
line, and refuses to start on a corrupt mid-file row. Inspect or export it without kubectl with:

```sh
curl -s 'http://console.match-eu-1.example/api/v1/audit?limit=100&actor=alice'
curl -s 'http://console.match-eu-1.example/api/v1/audit?action=upgrade-shard&from=1798070400'
curl -sS -o audit.csv 'http://console.match-eu-1.example/api/v1/audit/export?format=csv&actor=alice'
```

Attribution comes from trusted gateway/operator headers (`X-Actor`/`X-Forwarded-User`, `X-Audit-Reason`,
`X-Operation-ID`, `X-Approval-ID`); until #61a adds OIDC they are not verified identity, so keep the
manager on an operator-only network.

**JSON demo fallback.** `serve --state /data/catalog.json` still works for local demos. The
reference manifest mounts `/data` on the `match-manager-audit` PVC, so persisted JSON demo state and
the audit log survive pod restarts; if you run `serve --state` without `--audit-log`, audit history
stays inside `catalog.json` only. The quickstart manager uses its own
`quickstart-manager-audit` PVC for `/data/audit.jsonl`. If you retrofit an older manifest with an
`emptyDir`, a Deployment rollout reseeds the 3-shard demo catalog and loses symbols, routes,
disabled states and audit history. Use a PVC:

```yaml
apiVersion: v1
kind: PersistentVolumeClaim
metadata:
  name: match-manager-state
  namespace: match-control
spec:
  accessModes: [ReadWriteOnce]
  storageClassName: local-path
  resources:
    requests:
      storage: 1Gi
```

```sh
kubectl apply -f manager-state-pvc.yaml
# Save the current catalog first; this patch rolls the manager.
curl -s http://console.match-eu-1.example/api/v1/catalog > /tmp/manager-catalog.json
kubectl -n match-control patch deploy match-manager --type=json \
  -p='[{"op":"replace","path":"/spec/template/spec/volumes/0","value":{"name":"data","persistentVolumeClaim":{"claimName":"match-manager-state"}}}]'
kubectl -n match-control rollout status deploy/match-manager --timeout=120s
```

In JSON mode, export the catalog before any manager rollout and recreate desired state through
`POST /api/v1/bundles`, `POST /api/v1/shards` and `POST /api/v1/symbols` if the file is lost. This
does not restart engines; it only rebuilds the manager's view.
In JSON/offline demo mode only, `POST /api/v1/shards/{shard}/simulate?scenario=ready` makes the
demo GUI's synthesized route status honest and never changes engine state; CRD mode refuses it
with `409 simulate_live_mode`.

### Troubleshooting

| Symptom | Check |
|---|---|
| Manager pod restarted and the catalog looks like the 3-shard demo | JSON mode only: `/data` is an `emptyDir` or `--state` was not set. Use CRD mode or recreate from the saved catalog/bundles. CRD mode rebuilds from CRDs. |
| `kubernetes_api` 403 in CRD mode | The manager ServiceAccount lacks RBAC or its token is not mounted. Apply `deploy/rbac.yaml`, set `serviceAccountName: match-manager`, and `automountServiceAccountToken: true`. |
| `kubernetes_api` 404 in CRD mode | The eighteen `matching.io` CRDs are not installed (seventeen control-plane kinds plus the auxiliary `MarketDataRegistration` CRD). Run `cargo run -- crds \| kubectl apply -f -`. |
| CRD manager starts with an empty catalog | No CRs exist in the listed namespaces, or list/watch RBAC is missing. Restore with `crd-restore` or create symbols/shards through the API. |
| Operator has no Lease holder | Check `kubectl -n match-control get lease match-engine-operator`; verify the `match-operator` ServiceAccount has `coordination.k8s.io/leases` permissions and the pod token is mounted. |
| Operator cannot apply workloads | Check the `match-operator` ClusterRole for StatefulSet/Service/ConfigMap/PDB/NetworkPolicy create/update/delete, pods list/watch/patch/delete, and CR `patch`/`update` for migration. |
| Route status stays Pending | The operator could not reach `<pod>.<shard>-headless.<ns>.svc:httpPort/health` or no engine reports a leader. Check readiness, the NetworkPolicy and the console cluster view. |
| Leader Service has no endpoints | Only dedicated shards get a leader Service. Check `SymbolDeployment.status.leaderPod`; the operator removes `matching.io/role=leader` when no leader is reported. |
| Operator pruned objects unexpectedly | Check the `--namespace` scope and that the shard still exists in its CRDs. Objects without the managed-by label are never pruned; PVCs are never pruned by the operator. |
| `ImagePullBackOff` / old engine console without the symbol header | The image was rebuilt but the pod was not recreated. Use `imagePullPolicy: IfNotPresent`, then `kubectl -n match-eu-1 rollout restart statefulset/<shard>` and wait for `/ready`. |
| `409 restart_required` on add/stop/start | The shard is containers mode with other active engines; use supervisor mode, an empty shard, or explicitly opt into `allowRestart`. |
| Image update is blocked with `ReleaseCompatible=False` | The target wire/snapshot release is incompatible with the applied pod annotations, or the pods lack annotations. Inspect `SymbolShard.status.releaseBlock`; plan a stop-the-world upgrade, or set `spec.release.mixedVersionSafe: true` only when the target image can tolerate mixed peers. |
| Stop shows `Disabled` but the symbol container is still running | The manager only wrote desired state. Check `kubectl -n match-control logs deploy/match-operator` for a StatefulSet apply error. An adopted StatefulSet can keep `kubectl-client-side-apply` list ownership; a container removal then fails SSA validation (`containers[0].image: Required value`). Operator v6+ retries that StatefulSet with a merge patch automatically. Confirm the rollout with `kubectl -n match-eu-1 get sts <shard> -o jsonpath='{.status.updatedReplicas}'` and the operator `deleted one outdated pod` logs. |
| `409 shard_not_idle` on drop | Stop every symbol in the shard first; the error names the active ones. Apply the updated ConfigMap before retrying. |
| Drop returned `200` but pods/StatefulSet still exist | The manager only wrote desired state. Prune with the manifests saved before the drop: `kubectl -n match-eu-1 delete -f /tmp/<shard>-manifests.json --ignore-not-found`. |
| Reserved shard drop shows no PVCs or workloads | Expected: a reserved shard never materialized. Verify the catalog returns `404` and no object with the shard name exists; there is nothing else to clean up. |
| Drop with `retainStorage: true` but PVCs are gone | The operator or namespace cleanup deleted them; the manager cannot recreate data. Restore from backup or re-initialize the shard. |
| Restored shard pods stay `Pending` or do not see old data | Recreate the same shard name, replica count, slots/ports and storage class; PVC names are `data-<shard>-<pod>`. Different ports or names do not rebind the old claims or rejoin the old group. |
| `start` marks `Active` but the child is missing | The ConfigMap was not applied yet, or kubelet has not propagated it. Apply only the ConfigMap and check `/processes`; propagation can take up to a minute. |
| `start` returns `409 restart_required` | Containers mode has other active engines. Use `{"allowRestart": true}` only if a pod-by-pod roll is acceptable. |
| Manager shows a symbol `Active` but the engine is stopped | The catalog was rebuilt after a manager restart; use `/start` (or the GUI **start**) to make the desired state match the engine, then verify `/ready`. |
| Shard detail shows `freeSlots` unchanged after stop | Expected: disabled deployments retain their slot until the shard is dropped or the symbol is deleted. |
| `delete-storage` selected but PVCs remain | The manager does not delete PVCs. Apply the returned step with `kubectl delete pvc data-<shard>-0 ...`. |
| Supervisor does not start/stop a child after a ConfigMap change | Kubelet propagation can take up to a minute; the supervisor polls every 1s. Check `kubectl exec <pod> -- curl -s :9090/processes` and the mounted `processes.json`. |
| Engine console proxy returns `502` | The manager cannot resolve/dial `<pod>.<shard>-headless.<namespace>.svc:httpPort`; check the NetworkPolicy, DNS and that the pod is Ready. |
| Engine console proxy returns `409 process_disabled` | The deployment is `Disabled`; use **start** first. |
| `/init` fails with “already initialized” | Never re-run `/init`; a restarted engine recovers from its PVC and should not be re-bootstrapped. A retained shard restore must not re-initialize intact data. |

### Cleanup and teardown

Full demo wipe (deletes all engine data, retained PVCs and CRDs included):

```sh
# Export CRD desired state first if you may restore it later and use CRD mode.
cargo run --manifest-path k8s_control_plane/Cargo.toml -- \
  crd-backup --out /tmp/crd-catalog.json || true
kubectl delete namespace match-control
kubectl delete namespace match-eu-1
kubectl delete -f k8s_control_plane/deploy/crds.yaml --ignore-not-found
```

Safe teardown that keeps data:

1. Save `/api/v1/catalog` and each shard's manifests (see [Drop a shard](#drop-a-shard)).
2. Stop every symbol and apply the updated ConfigMaps.
3. Drop each shard with `{"retainStorage": true}`.
4. Delete the workloads with the saved manifests, but keep the `match-eu-1` namespace and its
   `data-<shard>-<pod>` PVCs.
5. Delete the manager Deployment/Service if you no longer need the GUI; recreating it later with
   `--state` or rebundling the saved catalog does not touch the engines or PVCs.

Do **not** delete the `match-eu-1` namespace when you intend to keep storage: namespace deletion
cascades to PVCs. Deleting a namespace or PVC bypasses the manager's retention choice and is
irreversible.
