# Performance measurements

> Engine benchmark commands below run from `match_engine/` or with
> `--manifest-path match_engine/Cargo.toml` from the repository root. Standalone-project benchmarks
> use their own manifests.

**Current live order-API results:** re-baselined **2026-12-27** (`14:26Z` canonical run) on the
reference Apple M4 (`arm64`) OrbStack lab after the #67f–#67i finish deployment; see
[Canonical HFT gates and live order-API baseline](#canonical-hft-gates-and-live-order-api-baseline-2026-12-27)
below. That section is the single source of truth for current API figures, deployment tags,
source commit, gates and harness configuration. The older 2026-12-26 HFT pass and the
2026-12-27 #67f–#67i partial follow-up sections below it are marked **historical** and are kept
only for comparison; the earlier `07:04Z` #67j canonical snapshot is recorded in
[`HISTORY.md`](./HISTORY.md). These are millisecond-class baseline measurements, not yet
HFT-ready; the gap audit and tuning tasks are tracked in [`TODO.md`](./TODO.md) as #67f–#67m.

The remaining sections after the historical live-API block are dated engineering benchmarks for
the engine, ledger, storage, market-data and client paths. Each section states its own date,
toolchain and setup (older runs used Rust 1.93.1/1.100.1; the current Docker/release toolchain is
Rust 1.100.1). They are retained for regression context, not as current API numbers. All results
are engineering baselines, not capacity guarantees; rerun on the deployment hardware before using
them for sizing.

## Canonical HFT gates and live order-API baseline (2026-12-27)

This is the reproducible current table set for the live order API. It replaces the earlier 07:04Z
#67j baseline and the older "best observed" rows in the root READMEs, the order-system README and
the public site.

### Measurement provenance and harness

| Field | Value |
|---|---|
| Run timestamp (UTC) | `2026-12-27T14:26:49Z` (`bench_mm_latency.py`); `2026-12-27T14:33:31Z` (`bench_private_ws_latency.py`); raw ingress, dedicated options and wait runs in the same `14:25–14:35Z` window |
| Source | `f1e2ade12cfc72b15fcc8e91242d9f018931f19a` plus the uncommitted 2026-12-27 `#67f–#67i` finish working tree |
| Live deployment | Order BFF `matchengine-order-system:0.0.41-67finish3`; engine shards `matchengine-raft:0.0.41-67finish1` on `quick-spot`, `quick-perp`, `quick-delivery` and `quick-options-270212` (all twelve pods carry `RAFT_WAL_FSYNC_MS=0`, `MATCHENGINE_ASYNC_WAL=1`, `RAFT_CORE_WORKERS=2`; retired `quick-options-261225` deleted, its clone template persisted in `OptionLedgerService.status.templateShard`); spot/perp/delivery ledgers `matchengine-ledger`/`matchengine-perp-ledger`/`matchengine-delivery-ledger:0.0.41-wait1` (spot router `0.0.41-spotfast2`, perp router `0.0.41-fast1`); options ledger `matchengine-options-ledger:0.0.41-wait2` (pricer `0.0.41-fast2`); control plane `matchengine-k8s-control-plane:0.0.41-67finish2` |
| Host / venue | Apple M4 (`arm64`), local OrbStack Kubernetes lab `match-quickstart`, `http://127.0.0.1:18081` / `ws://127.0.0.1:18081`; shared host load average ~4.2–5.5 (OrbStack helper + desktop processes) |
| Load conditions | `liquidity-rs` makers and `trade_sim` stopped; probe user `3` (funded via the wallet bridge: 100,000 USDT perp, 10 BTC delivery, ~3.0M USD options; spot seeded); HPA `quick-orders` at **1 replica** for the canonical, raw-ingress, wait and options runs, then at **2 replicas** after a CPU scale-up during the private-WS/80-sample accept runs; no leftover open orders after any run |
| Read/write harness | `liquidity-rs/scripts/bench_mm_latency.py`: persistent `httpx.Client` (64 keep-alive connections), 80 sequential samples per read endpoint, 20 single cycles per product, 12 × 10-order batches; options single `wait_ms=500`, options batch cancel `POST /options/v1/orders/cancel/batch` with `wait_ms=2000`, events pages `limit=100` |
| Private-WS harness | `liquidity-rs/scripts/bench_private_ws_latency.py`: persistent HTTP client + one persistent private WebSocket per product, 30 cycles/product, 5 account-update samples, 1 ms REST bound polling |
| Raw ingress harness | `/tmp/bench_ingress_raw.py`: `http.client` persistent keep-alive connections, 80 sequential samples per endpoint, 16 workers × 256 (state/health/backends/options) or 128 (events) requests through the front door `127.0.0.1:18081`; `/tmp/bench_wait_67f.py` (20 single cycles × 4 products, 12 × 10-order batches) and `/tmp/bench_options_67g.py` (20 warm + 10 cold accepts, 20 waited cycles, 12 batch cancels + 8 old sequential cancels) |
| Raw output | `/tmp/67finish-*.json` (kept outside the repository; not checked-in report fixtures) |

Reproduce from the `liquidity-rs` workspace with bots stopped and cleaned up:

```shell
# Stop the supervisor and children so no maker/trade_sim load remains.
pkill -f scripts/supervise-bots.sh
python3 scripts/bench_mm_latency.py --base-url http://127.0.0.1:18081 --user 3 \
  --read-samples 80 --write-samples 20 --batch-samples 12 --batch-size 10 --out /tmp/67finish-mm.json
python3 scripts/bench_private_ws_latency.py --base-url http://127.0.0.1:18081 \
  --ws-url ws://127.0.0.1:18081 --iterations 30 --account-samples 5 \
  --products spot,perp,delivery,options --out /tmp/67finish-ws.json
python3 /tmp/bench_ingress_raw.py --host 127.0.0.1 --port 18081 \
  --samples 80 --workers 16 --total 256 --events-total 128 --out /tmp/67finish-ingress.json
python3 /tmp/bench_wait_67f.py --base-url http://127.0.0.1:18081 --user 3 \
  --samples 20 --batch-samples 12 --batch-size 10 --out /tmp/67finish-wait.json
python3 /tmp/bench_options_67g.py --base-url http://127.0.0.1:18081 --user 3 \
  --samples 20 --cold-samples 10 --batch-samples 12 --old-batch-samples 8 \
  --batch-size 10 --out /tmp/67finish-options.json
```

### Published HFT readiness gates (current status)

These are the published gates from `TODO.md` #67f–#67m evaluated against the canonical run and
the latest subsystem evidence. A gate is **met** only on the target path; host/load caveats do not
change the status.

| Gate | Target | Current evidence | Status |
|---|---|---|---:|
| Sequential reads (#67h) | p50 ≤1 ms, p99 ≤5 ms | Canonical httpx p50: state spot 0.50, spot `fresh=1` 0.91, perp 0.51, delivery 0.50, options 0.49, book 0.71, events 0.55/0.55, assets 0.57–0.93, backends 0.54, chain 0.51, overview 1.06, mark 0.47 ms; p99 ≤3.5 ms except backends 10.17 (one host stall). Raw ingress sequential p50 0.23–0.82 ms (fresh spot 1.15), p99 ≤4.67 ms except fresh spot 17.60 (one host stall) | **Partial**: p50 met except options overview 1.06 and `fresh=1` 0.91–1.15; rare host p99 outliers remain |
| 16-worker state polling (#67h) | p50 ≤2 ms, p90 ≤5 ms | Raw `http.client` ingress: spot 11,114 rps at **1.17 / 2.10 ms** p50/p90 (p99 3.42), perp 10,424 rps at **1.31 / 2.21 ms** (p99 3.17), against a raw `/health` floor 1.04 / 1.84 ms. Canonical Python `httpx` 16-worker path: spot 3,126 rps at 4.43 / 7.37 ms, perp 2,432 rps at 5.46 / 9.23 ms; the same `httpx` harness measures `/health` at 4.69 / 8.05 ms (client-bound) | **Partial**: raw ingress path meets; canonical `httpx` path is at its Python client floor |
| 16-worker event polling (#67h) | p50 ≤5 ms, p90 ≤20 ms | Canonical `httpx`: events spot 2,797 rps at **4.80 / 8.21 ms** (p99 9.89, 100-event pages); raw `http.client` ingress: spot 7,841 rps at **1.70 / 2.84 ms**, perp 7,131 rps at 1.77 / 3.05 ms, options 7,157 rps at 1.92 / 2.84 ms | **Met** |
| Waited single order path (#67f) | p50 ≤2 ms, p99 ≤5 ms | Canonical p50/p90/p99 (ms): spot place bound 9.45/16.60/16.82 (includes 5 ms REST polling), perp 9.02/11.39/14.80, delivery 4.63/5.53/6.07, options 5.04/5.54/6.55; amend spot/perp/delivery/options 5.49/4.99/4.93/1.52 p50, cancel 5.59/4.93/4.51/1.35 p50; dedicated wait script place 4.46–5.31, amend 4.43–5.96, cancel 4.51–5.81 p50 across products; `bff_outbox_wait` 4.19 / 7.34 / 10.49 ms | **Partial**: improved from 5.2–6.6 ms p50; waited place/amend/cancel p50 ≤2 and most p99 ≤5 still missed (options amend/cancel meet) |
| Options order path / batch cancel (#67g) | Accept ≤2/≤5 ms; batch cancel ≤5/≤10 ms | `wait_ms=0` accept: 20-sample p50 1.182 / p99 1.341 ms; 80-sample p50 1.446 / p90 2.181 / p99 **5.193** ms; cold >350 ms p50 4.355/p99 14.916. Waited place/amend/cancel p50 4.94/5.20/5.02 ms (p99 5.91/6.24/6.10); batch place wait 7.19/16.00 p50/p99. Native batch cancel (5 contracts, 10 orders): **6.95 ms p50 / 9.14 ms p99** dedicated run (canonical run 8.69/13.78 with host outlier), vs old sequential 30.39/44.96 ms | **Partial**: accept p50 met and 20-sample p99 met (80-sample p99 5.19 just above 5); waited place/amend/cancel and batch-cancel p50 remain above targets |
| 10-order batches (#67f/#67i) | Server-wait p50 ≤2 ms / p99 ≤5 ms; 128-order batch p99 ≤2 ms | Delivery server-wait bound 6.45/9.03 ms, options 8.98/11.16 ms p50/p99; spot/perp HTTP accept 1.79/1.66 ms, async all-bound client poll 21.17/18.70 ms (fresh-client/5 ms poll harness, not server wait); sequential 128-order batch historical clean-host p50/p99 563/622 µs | **Not met** for 10-order server wait; 128-order batch clean-host target met historically |
| Engine 5k offered/s + admission (#67i) | Service p99 ≤1 ms; sustained peak-admitted p99 ≤5 ms | Local `e2e` with `RAFT_CORE_WORKERS=2` (64 clients, 8 s, 5,000 offered/s, 200-write burst, market data): service p50 1.223 / p90 2.749 / p99 **4.431** / p99.9 6.358 ms, `raft_client_write` p50 590 µs / p99 2.36 ms; four-node no-fsync `RAFT_CORE_WORKERS=2` preconnected 256/512/1024 in flight p99 **3.80 / 13.87 / 6.97 ms** | **Not met**: 5k service p99 improved 8.47 → 4.43 ms; sustained peak-admitted p99 ≤5 missed at 512/1024 in flight |
| Durable write path (#67k) | Durable p99 ≤2 ms | Live three-voter every-append async WAL leaders: `wal_fsync` p50 1.31–1.44 / p90 2.36–3.15 / p99 3.67–6.82 ms, `raft_client_write` p50 2.88 / p99 5.77–11.53 ms; local four-node every-append async WAL sequential p50 12.08 / p99 18.28 ms (79 writes/s, host-loaded); single-node every-append historical p50/p99 3.9/5.0 ms | **Not met**; Linux/NVMe node measurement remains open |
| Options 1M-position apply (#67l) | Apply p99 ≤100 µs and no >1 ms stall | `PlaceOptionIntent` apply p99 3.9 µs uncontended / 35.7 µs under 4-reader contention; overlapping snapshot COW copy 88–152 ms (only an apply racing snapshot encode) | **Partial**: hot-path apply meets; snapshot-overlap stall exceeds 1 ms |
| Market-data end-to-end latency (#67m) | p50 ≤500 µs, p99 ≤2 ms | Throughput/bytes/RSS evidence only; no publish→Aeron/NATS→WS timestamp histograms yet | **Not met / unmeasured** |

### Canonical reads (80 sequential samples; ms, mean bytes)

| Endpoint | p50 | p90 | p99 | Mean bytes |
|---|---:|---:|---:|---:|
| `/api/v1/state` spot (`depth=20`, `include_backends=false`) | 0.50 | 0.58 | 2.47 | 2,706 |
| `/api/v1/state` spot `fresh=1` | 0.91 | 1.02 | 1.22 | 2,706 |
| `/api/v1/state` perp | 0.51 | 0.60 | 1.01 | 4,408 |
| `/api/v1/state` perp `fresh=1` | 0.88 | 1.42 | 3.13 | 4,408 |
| `/api/v1/state` delivery | 0.50 | 0.55 | 1.06 | 3,826 |
| `/api/v1/state` options | 0.49 | 0.55 | 1.07 | 3,121 |
| `/api/v1/assets` spot | 0.93 | 1.17 | 1.58 | 391 |
| `/api/v1/assets` perp | 0.83 | 1.20 | 2.55 | 504 |
| `/api/v1/assets` delivery | 0.82 | 1.20 | 1.82 | 482 |
| `/api/v1/assets` options | 0.57 | 0.65 | 0.84 | 193 |
| `/api/v1/book` spot (`limit=50`) | 0.71 | 0.81 | 0.93 | 1,390 |
| `/api/v1/events` spot (`limit=100`, `wait_ms=0`) | 0.55 | 0.70 | 1.04 | 32,459 |
| `/api/v1/events` perp (`limit=100`, `wait_ms=0`) | 0.55 | 0.66 | 1.03 | 32,495 |
| `/api/v1/backends` | 0.54 | 0.87 | 10.17 | 35,382 |
| `/demo/api/perp/positions` | 0.46 | 0.53 | 1.15 | 340 |
| `/demo/api/state` option (`depth=5`) | 0.56 | 0.72 | 3.50 | 39,500 |
| `/options/v1/chain` (`limit=500`) | 0.51 | 0.56 | 0.68 | 13,880 |
| `/options/v1/overview` | 1.06 | 1.35 | 1.85 | 229,784 |
| `/options/v1/orders` (`open=true`, `limit=512`) | 0.50 | 0.72 | 1.33 | 2 (empty; user 3 had no open orders after bots stopped) |
| `/options/v1/mark` | 0.47 | 0.53 | 0.61 | 1,120 |

### Raw `http.client` ingress reads (80 sequential samples; ms)

The front door now keeps upstream HTTP/1.1 keep-alive connections to ingress-nginx. These raw
client numbers are the server/ingress path without `httpx` client overhead:

| Endpoint | p50 | p90 | p99 | Mean bytes |
|---|---:|---:|---:|---:|
| `/health` | 0.26 | 0.41 | 0.91 | 15 |
| `/api/v1/state` spot | 0.29 | 0.43 | 0.79 | 2,706 |
| `/api/v1/state` spot `fresh=1` | 1.15 | 3.26 | 17.60 | 2,706 |
| `/api/v1/state` perp | 0.30 | 0.39 | 1.68 | 4,393 |
| `/api/v1/state` delivery | 0.26 | 0.32 | 0.92 | 3,826 |
| `/api/v1/state` options | 0.27 | 0.37 | 1.32 | 3,153 |
| `/api/v1/state` spot full (`include_backends=true`) | 0.33 | 0.66 | 3.26 | 38,100 |
| `/api/v1/events` spot / perp / options (`limit=100`, `wait_ms=0`) | 0.30 / 0.29 / 0.36 | 0.37 / 0.36 / 0.97 | 0.82 / 0.95 / 3.32 | 32,465 / 32,482 / 30,096 |
| `/api/v1/backends` | 0.44 | 0.74 | 4.67 | 35,382 |
| `/api/v1/assets` spot / options | 0.82 / 0.48 | 1.36 / 0.89 | 1.95 / 2.02 | 391 / 193 |
| `/options/v1/chain` (`limit=500`) | 0.38 | 0.78 | 1.87 | 13,841 |
| `/options/v1/overview` | 0.67 | 0.95 | 2.77 | 233,512 |
| `/options/v1/orders` (`open=true`) | 0.23 | 0.27 | 0.60 | 2 (empty) |
| `/options/v1/mark` | 0.23 | 0.26 | 0.28 | 1,123 |

### Canonical concurrent reads (16 persistent keep-alive clients)

| Workload | Requests | Throughput | p50 | p90 | p99 |
|---|---:|---:|---:|---:|---:|
| Spot state (`target=gbpusd`), `httpx` client | 256 | 3,126 rps | 4.43 ms | 7.37 ms | 11.18 ms |
| Perp state (`target=btcusdt-perp`), `httpx` client | 256 | 2,432 rps | 5.46 ms | 9.23 ms | 13.84 ms |
| Spot events (`limit=100`, `wait_ms=0`), `httpx` client | 128 | 2,797 rps | 4.80 ms | 8.21 ms | 9.89 ms |
| Spot state, raw `http.client` ingress | 256 | 11,114 rps | 1.17 ms | 2.10 ms | 3.42 ms |
| Perp state, raw `http.client` ingress | 256 | 10,424 rps | 1.31 ms | 2.21 ms | 3.17 ms |
| Spot events, raw `http.client` ingress | 128 | 7,841 rps | 1.70 ms | 2.84 ms | 4.30 ms |
| Perp events, raw `http.client` ingress | 128 | 7,131 rps | 1.77 ms | 3.05 ms | 3.99 ms |
| Options events, raw `http.client` ingress | 128 | 7,157 rps | 1.92 ms | 2.84 ms | 3.99 ms |
| `/health` floor, raw `http.client` ingress | 256 | 12,349 rps | 1.04 ms | 1.84 ms | 3.13 ms |
| `/health` floor, `httpx` client | 256 | 2,923 rps | 4.69 ms | 8.05 ms | 12.68 ms |

The `httpx` 16-worker rows are bounded by the Python client harness itself: its concurrent
`/health` floor is 4.69 / 8.05 ms p50/p90 at 2.9k rps, while the raw `http.client` path reaches
1.04 / 1.84 ms at 12.3k rps and the state/events endpoints sit just above that raw health floor.

### Canonical single-order cycles (20 iterations/product; ms p50 / p90 / p99)

| Product | Operation | p50 | p90 | p99 |
|---|---|---:|---:|---:|
| spot | place HTTP (`202`) | 1.21 | 1.76 | 2.53 |
| spot | place bound (HTTP + 5 ms `wait_intent` polling) | 9.45 | 16.60 | 16.82 |
| spot | amend (`wait_ms=1000`) | 5.49 | 8.81 | 12.61 |
| spot | cancel (`wait_ms=1000`) | 5.59 | 7.00 | 9.72 |
| perp | place HTTP (`202`) | 0.98 | 1.28 | 1.88 |
| perp | place bound (HTTP + REST polling) | 9.02 | 11.39 | 14.80 |
| perp | amend (`wait_ms=1000`) | 4.99 | 5.59 | 15.47 |
| perp | cancel (`wait_ms=1000`) | 4.93 | 5.58 | 5.83 |
| delivery | place (`wait_ms=1000`) | 4.63 | 5.53 | 6.07 |
| delivery | amend (`wait_ms=1000`) | 4.93 | 5.91 | 9.48 |
| delivery | cancel (`wait_ms=1000`) | 4.51 | 5.14 | 5.42 |
| options | place (`wait_ms=500`) | 5.04 | 5.54 | 6.55 |
| options | place bound (`wait_ms=500`) | 5.06 | 5.55 | 6.57 |
| options | amend | 1.52 | 2.06 | 2.18 |
| options | cancel HTTP | 1.35 | 1.53 | 1.71 |
| options | cancel settle (HTTP + terminal wait) | 9.57 | 10.35 | 12.46 |

`place_bound` for spot/perp includes the harness's 5 ms REST poll; delivery/options place
requests include their ticket `wait_ms` and fall back to a 5 ms bound check if not returned bound.
The dedicated wait harness (ticket `wait_ms=1000`, 20 cycles) measured place/amend/cancel p50/p99:
spot 5.29/12.49, 5.61/9.30, 5.54/8.52; perp 4.94/6.99, 5.82/7.50, 5.65/12.90; delivery
4.46/6.33, 4.43/7.15, 4.51/11.25; options 5.31/8.09, 5.96/8.86, 5.81/8.07 ms.

### Canonical batch cycles (12 iterations × 10 orders; ms p50 / p90 / p99)

| Product | Operation | p50 | p90 | p99 |
|---|---|---:|---:|---:|
| spot | batch place HTTP (`202`) | 1.79 | 2.44 | 2.71 |
| spot | async all-10 bound (client poll; fresh `httpx` per order + 5 ms poll) | 21.17 | 26.36 | 28.56 |
| spot | batch cancel HTTP (`wait_ms=1000`) | 2.04 | 3.10 | 3.45 |
| perp | batch place HTTP (`202`) | 1.66 | 1.94 | 2.47 |
| perp | async all-10 bound (client poll; harness-inflated) | 18.70 | 19.33 | 19.68 |
| perp | batch cancel HTTP (`wait_ms=1000`) | 1.82 | 1.99 | 2.06 |
| delivery | batch place server-wait bound (`wait_ms=1000`) | 6.45 | 8.11 | 9.03 |
| delivery | batch cancel HTTP (`wait_ms=1000`) | 1.67 | 2.04 | 2.13 |
| options | batch place (`wait_ms=500`, 5 contracts) | 8.98 | 11.02 | 11.16 |
| options | batch cancel (`POST /options/v1/orders/cancel/batch`, `wait_ms=2000`) | 8.69 | 12.69 | 13.78 |

The spot/perp async all-bound rows are **not** server-wait measurements: `poll_many_intents`
creates a fresh `httpx.Client` per intent and polls every 5 ms, which costs ~18–21 ms on this
host even for already-bound orders. For server-wait batch bounds use the delivery/options rows
above or pass explicit per-ticket `wait_ms` to the BFF. The dedicated wait harness batches
(12 × 10 orders) measured p50/p99: spot 8.12/10.22, perp 7.21/9.81, delivery 6.92/16.32,
options 6.50/14.08 ms.

### Dedicated options path and batch-cancel run

Measured with `/tmp/bench_options_67g.py` (user 3, bots stopped) on the same deployment:

| Measurement | p50 ms | p95 ms | p99 ms |
|---|---:|---:|---:|
| `wait_ms=0` accept, 20 warm samples | **1.182** | 1.276 | **1.341** |
| `wait_ms=0` accept, 80 warm samples | **1.446** | 2.737 | 5.193 |
| `wait_ms=0` accept after >350 ms idle (10 samples) | 4.355 | 14.916 | 14.916 |
| Waited place (`wait_ms=1000`) | 4.938 | 5.733 | 5.907 |
| Waited amend | 5.204 | 6.039 | 6.242 |
| Waited cancel | 5.018 | 5.532 | 6.103 |
| 10-order batch place wait (`wait_ms=1000`) | 7.185 | 16.003 | 16.003 |
| Native batch cancel (5 contracts, 10 orders, `wait_ms=2000`) | **6.952** | 9.142 | **9.142** |
| Old sequential DELETE + terminal polling (8 samples) | 30.387 | 44.962 | 44.962 |

The 80-sample accept sweep was run after HPA scaled `quick-orders` to 2 replicas; the 20-sample
measurement and waited/batch run ran at 1 replica. A prior cold-accept sample is dominated by the
contract read and host wake; batch cancel is ~4.4× faster at p50 and ~4.9× faster at p99 than the
old sequential route while keeping per-item terminal status checks and idempotency.

### Canonical BFF server-side hops (bucket-bound quantiles)

| Hop | Count | p50 | p90 | p99 |
|---|---:|---:|---:|---:|
| `bff_ledger` (reserve/bind/amend/cancel/reject command RPC) | 60 | 0.30 ms | 0.49 ms | 1.44 ms |
| `bff_outbox_wait` (ledger applied wait + dispatcher claim/engine write/bind) | 40 | 4.19 ms | 7.34 ms | 10.49 ms |
| `bff_total` (mixed immediate accepts + waited mutations) | 96 | 0.85 ms | 5.77 ms | 8.39 ms |

### Canonical engine-leader write hops (canonical mm writes; bucket-bound quantiles, 84 writes/product)

`kubectl exec` `/latency/status` diffs on the leaders of the four benchmark targets:

| Product leader | `raft_client_write` p50 / p90 / p99 | `wal_fsync` p50 / p90 / p99 | `wal_append` p50 / p99 | `sm_apply` p50 / p99 |
|---|---|---|---|---|
| spot (`quick-spot-0`) | 2.88 / 6.29 / 8.39 ms | 1.18 / 2.88 / 6.29 ms | 0.012 / 0.033 ms | 0.098 / 1.311 ms |
| perp (`quick-perp-1`) | 2.88 / 4.72 / 11.53 ms | 1.31 / 2.36 / 6.82 ms | 0.011 / 0.031 ms | 0.037 / 0.426 ms |
| delivery (`quick-delivery-1`) | 2.88 / 4.19 / 6.82 ms | 1.44 / 2.88 / 5.24 ms | 0.011 / 0.027 ms | 0.025 / 0.492 ms |
| options (`quick-options-270212-1`) | 2.88 / 4.72 / 6.29 ms | 1.31 / 2.62 / 3.67 ms | 0.009 / 0.057 ms | 0.012 / 0.426 ms |

The async WAL keeps page-cache append and `save_committed` inline and runs fsync on a dedicated
worker; with `broadcast_submitted_on_append` the leader's fsync overlaps follower replication and
commit still waits for a quorum of durable logs. Compared with the pre-finish engine floor
(`raft_client_write` p50 4.72 / p90 27.26 ms, `wal_fsync` p50 1.57 ms), leader p50 dropped to
~2.9 ms and p90 to 4–6 ms; the every-append fsync plus ledger claim/bind writes still keep waited
order p50 above 2 ms and p99 above 5 ms on spot/perp/delivery/options. One delivery host stall
(279 ms max) is visible in the raw histogram and in the canonical p99 outlier for delivery.

### Canonical private WebSocket push vs REST (30 cycles/product)

Measured at `14:33:31Z` with `bench_private_ws_latency.py` after HPA scaled `quick-orders` to
2 replicas. Zero WebSocket events were missing across all four products; perp/delivery/options
preserved 30/30 client order IDs, while the combined-run spot pass preserved 29/30 (a spot-only
repeat preserved 30/30 with zero missing events). `delta` is WS arrival minus the corresponding
HTTP/REST completion; negative deltas mean the push arrived before the REST request returned
(expected where the REST request waits for bind/terminal confirmation).

| Product | Place HTTP p50/p99 | Place REST-poll bind p50/p99 | Place WS p50/p99 | Place WS−bind p50/p99 |
|---|---:|---:|---:|---:|
| spot | 1.25 / 4.43 ms | 5.40 / 10.85 ms | 5.76 / 429.01 ms* | −0.40 / +418.16 ms* |
| perp | 1.13 / 9.38 ms | 5.97 / 25.63 ms | 5.12 / 24.29 ms | −0.74 / +5.36 ms |
| delivery | 4.93 / 19.68 ms | 4.93 / 19.68 ms | 7.61 / 20.22 ms | +2.69 / +4.43 ms |
| options | 5.25 / 10.55 ms | 5.25 / 10.55 ms | 1.52 / 6.20 ms | −3.52 / −1.91 ms |

\*One spot place-WS sample hit a 429 ms host stall; the spot-only repeat measured place WS
7.17 / 12.89 ms p50/p99 and 30/30 client IDs.

| Product | Amend HTTP / WS / Δ p50 | Cancel HTTP / WS / Δ p50 | Amend / cancel terminal WS p50 |
|---|---:|---:|---:|
| spot | 5.04 / 5.25 / +0.03 ms | 5.52 / 4.99 / −0.48 ms | — |
| perp | 5.44 / 5.47 / −0.04 ms | 5.12 / 4.45 / −0.75 ms | — |
| delivery | 5.55 / 5.34 / −0.06 ms | 5.21 / 4.72 / −0.53 ms | — |
| options | 1.60 / 0.25 / −1.35 ms | 1.66 / 0.26 / −1.40 ms | 5.55 / 5.45 ms (amend done / cancel done) |

Options account-update pushes measured p50 0.25–0.28 ms (place/amend/cancel); spot/perp/delivery
account pushes remain governed by their adaptive asset poll (roughly 7–21 ms spot and ~160 ms
perp/delivery on this run) and are not used as order-event gates.

### Local write-tail benchmark evidence (2026-12-27 finish)

Run on the same host from the repository working tree after the finish changes:

- **Single-node no-fsync `e2e` with `RAFT_CORE_WORKERS=2`** (`--duration 8 --clients 64 --rate
  5000 --burst 200 --burst-at-ms 4000 --market-data`): 5,015 writes/s; service p50 **1.223 ms** /
  p90 **2.749 ms** / p99 **4.431 ms** / p99.9 6.358 ms (previous host-loaded run 8.47 ms p99);
  open-loop+microburst p50 2.745 / p99 7.448 ms; `raft_client_write` p50 590 µs / p99 2.36 ms;
  `wal_append` p50 5.6 µs / p99 180 µs; `sm_apply` p50 1.15 µs / p99 13.3 µs; microburst service
  p50 10.73 / p99 13.21 ms. The 5k service p99 ≤1 ms gate remains unmet; the remaining floor is
  OpenRaft wait + host scheduling.
- **Four-node no-fsync `cluster_e2e` with `RAFT_CORE_WORKERS=2`** (`--rounds 1
  --concurrency-only --preconnect --clients 256,512,1024 --max-inflight-writes 1024`):
  256 clients 87,877 writes/s, p50 2.75 / p99 **3.80 ms**; 512 clients 84,657 writes/s, p50 4.22
  / p99 **13.87 ms** (host outlier); 1,024 clients 97,919 writes/s, p50 4.67 / p99 **6.97 ms**
  (3/4 quorum); all requests accepted within the 1,024-request admission bound.
- **Four-node every-append async WAL with `RAFT_CORE_WORKERS=2`** (`RAFT_WAL_FSYNC_MS=0
  MATCHENGINE_ASYNC_WAL=1`, `--rounds 1`): sequential `/write` 79 writes/s, p50 **12.08 ms** /
  p99 **18.28 ms** (host-loaded; earlier loaded sample p50 10.77 ms); 128-order batch 8,976
  orders/s p50 14.38 / p99 21.07 ms; 100×32 concurrent batches 81,769 orders/s p50 37.9 / p99
  39.1 ms; leader `wal_fsync` p50 3.93 ms / p99 12.58 ms, follower `wal_fsync` p50 9.44 ms /
  p99 18.87–20.97 ms. The four-voter durable p99 ≤2 ms gate remains open and needs a Linux/NVMe
  node measurement plus group-commit/fsync work.

### Current-HEAD book-only re-pin (2026-12-27)

`book_replay --matrix` (3 fresh runs, `f1e2ade` plus the current working tree, no other local
nodes) re-pins the occupancy envelope on current HEAD:

| Scenario | Median | M ops/s (median) | Range M ops/s | CV |
|---|---:|---:|---:|---:|
| `static` | 13.99–15.17 ms | **3.38** | 3.30–3.58 | 1.9–8.9% |
| `normal` | 8.63–9.58 ms | 5.63 | 5.22–5.79 | 1.1–5.8% |
| `wide-swing` | 8.27–8.65 ms | 5.89 | 5.78–6.04 | 2.3–6.2% |
| `flash-crash` | 7.45–8.43 ms | 6.43 | 5.93–6.72 | 1.3–9.7% |

The current-HEAD worst-case `static` shape is **3.30–3.58 M ops/s** (median 3.38), replacing the
2026-11-10 `ee07ba0` snapshot in the historical section below. `book_replay` standard cases on the
same tree: deep sweep 100 levels best 111.8 µs (8.94M fills/s), deep sweep single level 3.86 ms
(5.19M fills/s), deep cancel 336.1 µs (14.87M cancels/s), BBO advance 132.4 µs (15.10M
advances/s), BBO query 2.582 ms (387.3M queries/s). `replay_mix` warm whole-replay best 32.51 ms
/ p50 35.33 ms / p99 50.73 ms (**3.08M ops/s**). These are single-process book-only numbers, not
end-to-end capacity; historical `ee07ba0` values remain below for comparison.

## Historical: live order-API latency (2026-12-26 HFT pass and 2026-12-27 partial follow-ups)

> **Historical measurements only.** Everything in this section through the `### Reproduce`
> subsection predates the canonical 2026-12-27 deployment/table above and mixes earlier image
> tags (`0.0.41-latency2` / `fast*` / `batchperf1/2` / `wait1/2` / `opt67g4` / `67h7`). It is
> retained for comparison; do not cite these rows as current baselines. In particular the
> `0.0.41-latency2` rows predate `batchperf2` wait scheduling and spot per-ticket `wait_ms`, and
> the async `place_bound_all` rows use a fresh `httpx` client per order plus 5 ms polling.
> The #67a BFF ledger-only 14.10/32.82 ms row in the earlier per-hop study is a pre-fix
> fixed-poll fixture (now superseded by `bff_outbox_wait` p50 4.19 ms above).

These historical rows are millisecond-class baseline measurements, **not HFT-ready**; see
`TODO.md` #67f–#67m and the canonical tables above for the current gap status.

Measured against the live local venue at `http://127.0.0.1:8080` (`match-quickstart` on OrbStack)
with `trade_sim` paused:

- Reference host: Apple M4 (`arm64`), local OrbStack Kubernetes lab, HTTP/1.1 keep-alive clients.
- Samples: **80** per read endpoint, **20** single-order cycles per product, **10 iterations ×
  10 orders** per batch product (`scripts/bench_mm_latency.py` in the liquidity-rs workspace);
  the follow-up batch table uses **30 iterations × 10 orders**.
- Deployment at measurement time: read/concurrent/single/BFF-hop tables were measured on order
  BFF `0.0.41-latency2`, spot ledger `0.0.41-spotfast2`, perp ledger `0.0.41-fast1`, delivery
  ledger `0.0.41-fast1`, options ledger `0.0.41-fast2`, engine shards `0.0.41-nodelay1`. Batch
  follow-up rows use order BFF `0.0.41-batchperf2`, perp/delivery/options ledgers
  `0.0.41-batchperf1` (spot ledger unchanged, engine shards `0.0.41-nodelay1`), all services
  Ready; the final lab reroll to `0.0.41-batchperf2` ledgers keeps repeated page order views
  without changing the measured wait/dispatch paths. The current lab runs order BFF
  `0.0.41-batchperf2`, perp/delivery/options ledgers and workers `0.0.41-logfix1`, spot ledger
  `0.0.41-spotfast2`, engine shards `0.0.41-nodelay1` (`logfix1` changes startup/health/retry
  only). Single-order and BFF-hop rows predate the `batchperf2` wait-schedule changes (`wait_delay`
  and spot per-ticket `wait_ms`) and are stale; superseded by the canonical 2026-12-27 baseline above. Raw benchmark output stayed
  outside `reports/`.
- Tail caveat: the BFF HPA ran at 1–3 replicas and macOS/OrbStack scheduling adds occasional
  millisecond-to-hundred-millisecond outliers. Compare p50/p90 and rerun warm; a single-replica
  run can inflate p95/p99 without changing the median path.

### Reads (p50, ms)

Sequential warm requests, 80 samples/endpoint. p50 is stable across runs; normal p95 is
~1–6 ms, while rare host-scheduling stalls can lift a single-run p95/p99.

| Endpoint | p50 | Endpoint | p50 |
|---|---:|---|---:|
| `/api/v1/state` spot (cached) | 1.87 | `/api/v1/state` spot `fresh=1` | 2.26 |
| `/api/v1/state` perp (cached) | 1.51 | `/api/v1/state` perp `fresh=1` | 2.43 |
| `/api/v1/state` delivery | 1.34 | `/api/v1/state` options | 1.20 |
| `/api/v1/book` spot | 1.24 | `/api/v1/backends` | 1.72 |
| `/api/v1/events` spot | 1.48 | `/api/v1/events` perp | 1.69 |
| `/api/v1/assets` spot | 1.30 | `/api/v1/assets` perp | 1.18 |
| `/api/v1/assets` delivery | 1.31 | `/api/v1/assets` options | 0.98 |
| `/demo/api/perp/positions` | 0.74 | `/demo/api/state` option | 3.09 |
| `/options/v1/chain` | 2.12 | `/options/v1/mark` | 0.68 |
| `/options/v1/orders` (open) | 2.50 | `/options/v1/overview` | 3.59 |

These replace the earlier ~42–46 ms stalls on fresh/perp/option reads.

### Concurrent reads (16 workers)

| Workload | Requests | Throughput | p50 | p90 |
|---|---:|---:|---:|---:|
| spot state (`state_spot_16`) | 256 | 1,899 rps | 5.42 ms | 11.35 ms |
| perp state (`state_perp_16`) | 256 | 1,729 rps | 5.95 ms | 12.66 ms |
| spot events (`events_spot_16`) | 128 | 339–430 rps | 10.7–24.5 ms | 86–91 ms |

Events throughput returns ~160 KB pages and remains host/HPA sensitive; perp state no longer
collapses under 16 pollers (baseline: 48.5 rps, 325 ms p50).

### Single-order cycles (ms, p50 / p95)

> **Stale rows:** measured on the pre-batch-follow-up `0.0.41-latency2` deployment; the later
> `wait_delay` and spot per-ticket `wait_ms` changes were not re-measured here; superseded by the canonical 2026-12-27 baseline above.

`place_http` is the immediate HTTP response; spot/perp place HTTP returns `202 pending_submit`.
Effective bind time includes client polling until `submit=done` and an engine sequence is present.
Delivery/options include their per-product `wait_ms` waits.

| Product | Operation | p50 | p95 |
|---|---|---:|---:|
| spot | place HTTP | 1.81 | 3.39 |
| spot | place bound | 10.78 | 14.77 |
| spot | amend | 9.38 | 20.59 |
| spot | cancel | 9.71 | 15.18 |
| perp | place HTTP | 1.99 | 3.33 |
| perp | place bound | 10.75 | 18.47 |
| perp | amend | 9.75 | 17.24 |
| perp | cancel | 9.25 | 14.27 |
| delivery | place | 9.64 | 13.83 |
| delivery | amend | 10.98 | 14.66 |
| delivery | cancel | 9.16 | 18.57 |
| options | place HTTP | 6.60 | 10.61 |
| options | place bound | 6.62 | 10.63 |
| options | amend | 1.72 | 2.14 |
| options | cancel HTTP | 1.63 | 4.06 |
| options | cancel settle | 10.81 | 13.86 |

### Batch placement (10 orders per batch, 30 iterations; ms, p50 / p95)

| Product | Metric | p50 | p95 |
|---|---|---:|---:|
| spot | batch place HTTP | 1.88 | 2.83 |
| spot | async all 10 bound (client poll) | 19.55 | 25.42 |
| spot | server wait all 10 bound (`wait_ms=1000`) | 10.76 | 15.40 |
| spot | batch cancel + terminal | 3.72 | 4.92 |
| perp | batch place HTTP | 1.84 | 3.99 |
| perp | async all 10 bound (client poll) | 18.37 | 26.45 |
| perp | server wait all 10 bound (`wait_ms=1000`) | 10.15 | 11.68 |
| perp | batch cancel + terminal | 2.17 | 3.71 |
| delivery | batch place bound (`wait_ms=1000`) | 9.49 | 12.73 |
| delivery | batch cancel + terminal | 2.52 | 3.11 |
| options | batch place bound (5 contracts, `wait_ms=500`) | 10.78 | 15.96 |
| options | cancel all 10 + terminal | 33.01 | 43.92 |

The server-wait rows cover one complete 10-order placement through the HTTP response with
per-ticket `wait_ms`; spot/perp server-wait rows come from 30 dedicated `wait_ms=1000` iterations,
while delivery/options are measured by the same script. The async spot/perp `place_bound_all`
rows instead return `202` immediately and then run `poll_many_intents`, which creates a fresh
`httpx.Client` per intent and sleeps 5 ms between polls. On the same host, polling ten
already-bound orders through that harness costs **18.7 ms p50**, so the async rows are dominated
by client-harness overhead rather than venue handoff; before the follow-up they were 22.02 /
21.05 ms. `cancel_all` includes the client's ten sequential `DELETE` calls plus terminal polling;
it is not a single server-side batch-cancel route (the 2026-12-27 #67g follow-up below adds
`POST /options/v1/orders/cancel/batch` and updates the benchmark to use it). The 2026-12-26 options dispatcher fix removes
the periodic ~500 ms batch-place tail seen in the baseline run.

### BFF server-side hops (interval, ms; fixed-bucket bounds)

> **Historical wait cadence:** the `bff_outbox_wait` row predates the batch-follow-up wait
> schedule and coalesced batch waits; use the canonical 2026-12-27 `bff_outbox_wait` row above instead.

| Hop | Count | p50 | p90 | p99 |
|---|---:|---:|---:|---:|
| `bff_ledger` | 60 | 0.43 | 0.85 | 1.57 |
| `bff_outbox_wait` | 40 | 6.82 | 10.49 | 18.87 |
| `bff_total` | 90 | 0.98 | 11.53 | 15.73 |

Main gains vs the 2026-12-26 baseline report: `state_perp` p50 135.9 → ~1.5 ms,
spot fresh state 87.9 → ~2.3 ms, book/backends/option-assets ~43–46 → ~1–2 ms, perp concurrent
state 48.5 rps / 325 ms → ~1,729 rps / 6 ms, single amend from 127–189 ms → 9–10 ms (options
44 → 1.7 ms), 10-order batch bounds from 142/517/510/130 ms to 10.8/10.2/9.5/10.8 ms server-wait
p50, and `bff_outbox_wait` p50 from 41.9 → 6.8 ms. Perp's pre-follow-up server-wait batch bound
was 17.2 ms p50; delivery/options were 12.5/12.9 ms in the previous pass.

### What changed in this pass

- **Transport:** `TCP_NODELAY` on leased engine/ledger tonic servers and clients.
- **BFF waits:** adaptive 250 µs→10 ms ledger polling (batch follow-up: 250 µs→1 ms through the
  bind window, then 2/5/10 ms); removed the fixed 25 ms spot-amend settle sleep; coalesced cached
  `/state` cursor checks and uncached perp/delivery state reads by `(user, asset)` with
  read-your-writes barriers.
- **Spot path:** dispatcher retry throttle keyed by outbox generation (repeat amends dispatch
  immediately); router applies independent ledger cells concurrently, skips redundant trailing
  cursor writes, keeps a persistent `StreamEvents` connection in the quickstart lab, and retries
  unbound pages from 250 µs instead of 25 ms.
- **All ledgers:** adaptive 250 µs→250 ms `UnknownSequence` bind-race backoff; perp/delivery/
  options dispatchers no longer sleep a second `idle` interval after `AwaitPending`; options
  dispatcher writes independent contract targets concurrently, commits binds in one ledger
  batch, and reloads targets only between ticks.
- **Replay/batches:** router posting replays are idempotent; spot/perp/delivery/options batches
  use the existing ledger `SubmitBatch` and engine `Batch` paths.
- **Batch follow-up (2026-12-26):** BFF batch waits coalesce all pending intents on a shard into
  one batched `GetOrders` read per attempt and poll at 250 µs→1 ms through the first ~11 ms bind
  window before 2/5/10 ms backoff; spot batch tickets now honor per-ticket `wait_ms`. Perp and
  delivery ledgers expose an additive `GetOrders` RPC (postcard wire/snapshot versions unchanged;
  clients fall back to bounded-concurrency single reads on `Unimplemented`), and their dispatchers
  read a claimed page in one RPC and cache immutable instrument/contract→target mappings. The
  options dispatcher caches contract→target mappings instead of re-reading all contract specs on
  every tick. No engine protocol or snapshot changes.

### 2026-12-27 #67f event-driven wait follow-up (partial)

Deployed `matchengine-order-system:0.0.41-wait2` and `matchengine-options-ledger:0.0.41-wait2`
over the `0.0.41-wait1` ledgers/dispatchers/workers (spot, perp, delivery, options and BFF pods
Ready). Method: same local `http://127.0.0.1:8080` venue with `trade_sim` paused, 20 single
cycles and 12×10-order batches; batch orders are cancelled between iterations so collateral and
book depth do not accumulate. Waited options amend now settles (the `--targets` ingestor runs
independent per-target long-poll loops).

| Product | Wait path | p50 ms | p99 ms |
|---|---|---:|---:|
| spot | place / amend / cancel | 6.50 / 6.32 / 6.26 | 8.19 / 7.68 / 7.28 |
| perp | place / amend / cancel | 6.49 / 6.60 / 6.38 | 8.21 / 12.26 / 12.62 |
| delivery | place / amend / cancel | 5.96 / 6.69 / 6.00 | 9.84 / 10.66 / 10.59 |
| options | place / amend / cancel | 5.66 / 5.61 / 5.60 | 14.25 / 11.89 / 13.15 |
| batch | 10-order place (spot/perp/delivery/options) | 8.33 / 6.54 / 6.42 / 6.45 | 11.81 / 9.01 / 8.06 / 8.41 |

Controlled 20-cycle spot hop delta on one BFF pod: `bff_ledger` p50 0.295 ms / p99 3.67 ms,
`bff_outbox_wait` p50 5.243 ms / p99 7.864 ms (2026-12-26 baseline: p50 6.82 / p99 18.87 ms),
`bff_total` p50 5.767 ms / p99 11.534 ms. Compared with the 2026-12-26 single/batch baseline,
waited p50 drops from 10.78/10.75/9.64 ms (spot/perp/delivery) to 6.50/6.49/5.96 ms and batch
p50 from 10.8/10.2/9.5/10.8 ms to 8.33/6.54/6.42/6.45 ms. The **≤2 ms p50 / ≤5 ms p99 target
is not met**: the engine leader reports `raft_client_write` p50 4.72 ms / p90 27.26 ms and
`wal_fsync` p50 1.57 ms with `RAFT_WAL_FSYNC_MS=0`, and the ledger claim/bind writes add two
more serial Raft steps around that engine write. Polling cadence and per-attempt `GetOrders`
loops are gone; the remaining floor needs #67i write-tail work or a durability-profile decision
(the engine pods keep every-append fsync).

### 2026-12-27 #67g options order path and server-side batch cancel (partial)

Measured on `match-quickstart` with order BFF `0.0.41-opt67g4` (the `opt67g1`-`g3` rollouts in
between tuned the entry path), `trade_sim` paused, 20 single cycles, 20×10-order batches and a
separate 80-sample steady HTTP-accept sweep. The external `bench_mm_latency.py` options
batch-cancel step now calls `POST /options/v1/orders/cancel/batch` with `wait_ms=2000` instead of
ten sequential DELETEs plus polling.

| Measurement | p50 ms | p99 ms | Target |
|---|---:|---:|---|
| Options HTTP accept (`wait_ms=0`), 80 steady samples | **1.419** | **3.775** | ≤2 / ≤5 **met** |
| Options HTTP accept after >350 ms idle (20/10 samples) | 3.41 | 5.54 | cold-gap caveat |
| Options waited place (`wait_ms=1000`) | 5.83 | 13.31 | ≤2 / ≤5 not met |
| Options waited amend / cancel | 6.25 / 6.33 | 7.46 / 10.84 | not met |
| Options 10-order batch place wait | 9.28 | 13.64 | - |
| Options batch cancel (new route, 5 contracts) | **9.29** | **14.57** | ≤5 / ≤10 not met |
| Options batch cancel (old sequential DELETE + poll) | 32.72 | 65.18 | baseline |
| Options batch cancel old baseline (2026-12-26 doc) | 33.01 | 43.92 | baseline |

The steady accept path returns `202` straight from the durable `PlaceOptionIntent` write without a
follow-up zero-wait bound probe and no longer performs a synchronous target close-only read; the
ledger reserve still validates contract/status/terms and target-close gates before any premium or
margin is held. The new explicit batch-cancel route does one `GetOrders` read and one `SubmitBatch`
per options ledger, groups engine cancels per target, and waits on one `WaitOrders` watch per
ledger for terminal/cancel-dead outcomes; it is ~3.5× faster than sequential cancels but remains
above the ≤5/≤10 target because the options engine leader reports `raft_client_write` p50 3.67 /
p90 12.58 ms with `wal_fsync` p50 1.44 / p90 5.24 ms under `RAFT_WAL_FSYNC_MS=0` (every-append
fsync), and the ledger claim/terminal batches add serial Raft steps. Waited place is likewise
blocked by that write floor. Closing either gap needs #67i write-tail work or a durability-profile
decision.

### 2026-12-27 #67h read/event concurrency and paging-tail latency (partial)

Measured on `match-quickstart` with order BFF `0.0.41-67h7` (all `quick-orders` pods Ready,
`/api/v1/ready` clean), `trade_sim` paused, 80 warm sequential samples per endpoint, 16 workers
for concurrent probes, and separate direct-pod (`kubectl port-forward` to one BFF replica) and
canonical ingress (`http://127.0.0.1:8080`) runs. The host was busy during these runs (OrbStack
helper CPU plus load average 6–20); the `health` floor was ~1.3–2.4 ms p50, so treat p99/tails as
host-sensitive. Event pages now default to **100** rows (`limit=100`, max 1,000) with the existing
`after_log_index`/`after_ordinal` cursor instead of ~160 KB 500-row pages; byte sizes below are
for the same endpoints.

| Change | Result |
|---|---|
| Compact `/api/v1/state` and full `/api/v1/state` (`include_backends=true`) serialized response caches | 5 ms poll-coalescing per `(target, depth, user)` / full `(target, depth, user)` behind per-query async slots; cleared on local writes/invalidation, `fresh=1` bypasses and repopulates |
| `/api/v1/events` serialized page cache | 10 ms poll-coalescing for `wait_ms=0` identical `(after, limit)` pages behind a per-query slot; long-polls bypass and serialize directly |
| `/api/v1/backends` serialized catalog cache | 5 ms coalescing then revalidated against options/delivery ledger applied sequences, target phases and catalog revision; cleared on catalog reload |
| Options reads | `/options/v1/overview` and `/options/v1/orders` cache serialized bodies validated every request against options ledger applied sequence + catalog revision; typed borrowed row/overview serializers replace per-row `serde_json::Value` trees; one `contracts()` read per options ledger for order pages |
| State assembly | One full-book snapshot read and parallel depth/sequence/spread/last-trade/node-status/market-data reads (`tokio::join!`); state, perp view, target metadata and backends catalog assembled concurrently |

**Direct one-pod sequential (p50 / p99 ms):** state spot 0.60–0.76 / 1.12–10.90, state perp
0.61–0.62 / 1.86–2.02, state delivery 1.35 / 4.04, state options 0.64 / 3.06, book 0.80–1.04 /
1.58–5.08, events spot 0.70–0.99 / 3.93–6.00, events perp 0.82–1.30 / 2.13–3.73, assets
0.68–1.27 / 0.94–3.74, backends 0.97–0.99 / 5.35–6.40, demo state option 0.84–0.95 / 2.38–2.60,
options chain 1.24–1.29 / 1.66–1.95, options overview 1.46–1.54 / 2.38–4.03, options orders
1.44–2.56 / 2.27–12.95, mark 0.65–1.16 / 2.29–4.56. Most core reads meet p50 ≤1 ms (state,
book, events, assets, backends, demo state) or are just above it (options overview/orders/chain
are bounded by the per-request ledger `stats` sequence probe; p99 outliers are host stalls).
Raw `http.client` 16-worker direct pod: state spot 2.26 / 3.77 p50/p90 (p99 5.61), state perp
2.15 / 3.55, events spot 2.89 / 5.37 (p99 7.04), events perp 2.85 / 4.60 — against a `health`
floor of 2.43 / 5.38 p50/p90 under the same host load.

**Canonical ingress + Python httpx 16-worker run (same deployment, p50 / p90 ms):** state spot
7.44 / 43.15, state perp 8.55 / 61.56, events spot 28.47 / 94.70, events perp 26.55 / 81.93;
ingress sequential p50 state 1.90 ms, events 1.05 ms, backends 4.90 ms. These runs did not meet
the concurrent state p50 ≤2 / p90 ≤5 ms or events p50 ≤5 / p90 ≤20 ms targets: the measured
`health` endpoint over the same ingress/httpx path was already ~2.3 ms p50 / ~5.5 ms p90 and
tens-of-ms at p99, the ingress opens an upstream connection per request without keepalive across
three BFF replicas (diluting per-process 5–10 ms caches), and the shared host was loaded. On the
direct raw-client path events meet the target and state is at the health floor; the ingress /
client-pool and sequence-probe tail work remains open.

### 2026-12-27 #67i write-tail profiling, BFF transport runtime and weighted admission (partial)

Measured on the reference host while the OrbStack VM was under heavy shared load (load average
8–44), so absolute tails are inflated relative to the earlier clean-host #67a tables; compare
within-run/paired numbers and treat the unchanged target as open. Work completed:

- **BFF outbound gRPC transport runtime (`order_system/src/grpc_runtime.rs`):** Actix gives each
  worker its own single-thread Tokio runtime. Tonic's lazy `Channel::new` spawns its HTTP/2 buffer
  driver on the runtime current at construction, which pinned every channel created by one worker
  to that worker's runtime and bounced traffic across Actix-worker runtimes. Engine and ledger
  channels now build inside a process-wide multi-thread `order-grpc` runtime
  (`ORDER_SYSTEM_GRPC_WORKERS`, default `2..=4`), the client cache is a short non-async mutex, and
  the first write attempt moves its postcard payload into the RPC instead of cloning it.
- **BFF write-side cache invalidation:** local engine writes clear only the affected target's
  serialized full-state entries and leave unrelated targets/ledger-read caches alone (backend
  JSON/state caches are already invalidated by the backend write path). Transient state/event
  serialized-body maps now clear at bounded entry counts so moving cursors or many users cannot
  grow them without bound.
- **Engine weighted write admission:** added `--max-inflight-write-orders` (env
  `MATCHENGINE_MAX_INFLIGHT_WRITE_ORDERS`, default **8,192**, `0` disables) alongside the
  existing request limit. Single requests cost one request slot and one order unit; a batch
  costs one request slot and its request count in order units. `GET /admission/status` adds
  `order_limit`, `in_flight_orders` and `peak_orders`; `--max-inflight-writes 0` still disables
  both bounds. This caps a 1,024-request storm of 128-order batches at 8,192 queued orders
  instead of 131,072 while admitting the measured 100×32 batch shape and preconnected single
  write sweeps unchanged. HTTP `/write` (including a `Batch` envelope), `/write_batch` and gRPC
  `Write` charge the same weight.

**5,000 offered writes/s, single-node no-fsync HTTP e2e** (current source, 8 s, 64 clients,
200-request burst at +4 s, market data enabled; host-loaded): service p50 1.20 ms / p90 2.73 ms /
p99 8.47 ms / p99.9 35.63 ms; `raft_client_write` p50 720.9 µs / p99 7.34 ms, `http_edge` p50
0.64 µs, `http_egress` p50 2.56 µs, `wal_append` p50 65.5 µs / p99 1.18 ms, `sm_apply` p50 0.64 µs,
market-data hops sub-µs at p50. The edge, JSON response and state-machine apply are not the
bottleneck; OpenRaft proposal/replication/commit wait and host scheduling dominate. Microburst
service p50 5.73 ms / p99 6.97 ms.

**BFF inline spot path, old vs new runtime A/B** (4 alternating 5 s runs each, 64 clients,
5,000 requested/s, 200 microburst, separate engine/BFF processes, `trade_sim` paused):

| Metric (median of 4 runs) | Old runtime | New transport runtime |
|---|---:|---:|
| BFF client service p50 / p90 / p99 | 2.46 / 4.73 / 15.98 ms | 2.41 / 4.08 / 8.16 ms |
| `bff_total` p50 / p90 | 2.10 / 4.19 ms | 2.16 / 3.54 ms |
| `bff_engine_write` p50 / p90 | 1.64 / 3.41 ms | 1.77 / 2.88 ms |
| engine `grpc_total` (same server code) | 0.72 ms p50 | 0.72 ms p50 |
| microburst service p50 | 8.68 ms | 9.07 ms |

The BFF outside-engine gap (`bff_total - bff_engine_write` p50) dropped from ~0.46 to ~0.39 ms
and service p90 improved ~14%, while p99 remains dominated by host stalls (range 6.8–14.9 ms new
vs 5.7–75.9 ms old). There is no clear p50 regression from the runtime split.

**Admission tests and open gap:** unit tests cover order-unit rejection/release and zero-limit
disabling; cluster integration verifies a 3-order batch returns `429` under a 2-unit budget, a
2-order batch and a single write are admitted, and `/admission/status` reports the new fields.
The 5k/s single-write target (service p99 ≤1 ms), sustained peak-admitted p99 ≤5 ms and the
host-loaded preconnected sweep remain **unmet**: the engine `raft_client_write` floor is ~0.6–0.7 ms
p50 and host/scheduler stalls lift p99 to multiple milliseconds; sequential 128-order batches
remain sub-ms on a clean host (historical `cluster_e2e` p50/p99 563/622 µs). Closing the
single-write gap needs an engine/OpenRaft tail investigation or a clean separate-host load
generator, not another BFF hop removal. Rolled out as `matchengine-order-system:0.0.41-67i1`
and `matchengine-raft:0.0.41-67i1` on all five engine shards through the manager upgrade API
(same wire v7/snapshot v11; shards report three updated/ready replicas and manager ready clean).

### Reproduce

From the liquidity-rs workspace (adjust the `trade_sim` PID/command as needed):

```shell
kill -STOP $(pgrep -f 'target/debug/trade_sim')
python3 scripts/bench_mm_latency.py \
  --base-url http://127.0.0.1:8080 \
  --read-samples 80 --write-samples 20 \
  --batch-samples 10 --batch-size 10 \
  --out /tmp/mm-api-latency-raw.json
kill -CONT $(pgrep -f 'target/debug/trade_sim')
```

### Order-API limits

- The bound path is still multi-hop (ledger reserve → dispatcher claim/engine write → router
  event ingest → BFF wait); expect ~9.5–10.8 ms p50 for a 10-order server-wait batch and
  ~8.8–10.5 ms p50 for a single waited place on this local lab, not sub-ms.
- Spot/perp `place_bound_all` in `bench_mm_latency.py` uses a fresh HTTP client per order and a
  5 ms poll loop; do not read that row as venue bind latency. Use per-ticket `wait_ms` or
  persistent connections/private WebSocket updates for the venue handoff.
- HPA replica count and host scheduling dominate tails; use at least two BFF replicas for
  latency-sensitive traffic and validate on deployment hardware.
- Reads above are warm; cold connections, rare host stalls, and snapshot/restart catch-up can
  produce millisecond-to-hundred-millisecond one-off tails.


> **Historical benchmark log:** the remaining sections are dated engineering snapshots for the
> engine, ledger, storage, market-data and client paths. Use the live order-API tables above for
> current venue API numbers; each historical section states its own date, setup and toolchain.

## Engine benchmark commands

```shell
cargo bench --bench matchengine   # order-book microbenchmarks
cargo bench --bench e2e           # submit -> commit -> apply -> response (multi-thread; -- current|both for A/B, --pin <cpu> on Linux)
cargo bench --bench e2e -- --duration 60 --clients 500  # sustained closed-loop load with process CPU and one-second samples
cargo bench --bench e2e -- --duration 10 --clients 64 --rate 50000  # fixed-rate open-loop: scheduled, dispatch and service latency
RAFT_WAL_FSYNC_MS=0 MATCHENGINE_ASYNC_WAL=1 cargo bench --features async-wal --bench e2e -- both  # prototype async WAL A/B
cargo bench --bench cluster_e2e -- --rounds 3  # four in-process no-fsync voters, leader-direct writes and batches
cargo bench --bench cluster_e2e -- --rounds 2 --concurrency-only  # 1/8/64/256/1024/4096-client sweep
cargo bench --bench cluster_e2e -- --rounds 4 --concurrency-only --clients 256,512,1024,2048 --max-inflight-writes 1024 --preconnect  # pre-connected admission sweep
cargo bench --bench read_e2e -- --policy both  # local /read, /linearizable_read, follower /follower_read and /events; ReadIndex vs local_lease (or --policy local_lease)
cargo bench --bench feed_load     # market-data feed at 50k/500k fills/s
cargo bench --manifest-path market_data_system/Cargo.toml --bench ws_fanout -- --clients 64 --updates 10000 --rate 20000  # WebSocket fan-out
cargo bench --bench storage       # WAL append/read/recovery
RAFT_WAL_FSYNC_MS=0 MATCHENGINE_ASYNC_WAL=1 cargo bench --features async-wal --bench storage  # prototype async WAL
cargo bench --bench p0_bench -- duplicate|read|read-page|snapshot  # P0 lock/scan A/B
cargo bench --bench book_replay   # book-only sweeps, deep cancels and BBO advances
cargo bench --bench book_replay -- --matrix  # occupancy scenario matrix: static/normal/wide-swing/flash-crash
cargo bench --bench replay_mix    # realistic add/cancel/amend/stop/iceberg replay with per-op percentiles
cargo bench --bench apply_path    # apply-path heap allocations per applied entry
cargo bench --bench apply_path -- --check   # exact allocation regression gate
cargo bench --bench book_replay -- --check  # loose warm p50/p99 gate
cargo bench --bench replay_mix -- --check   # loose whole-replay p50/p99 gate
```

Set `RAFT_CORE_WORKERS` to a positive worker count to run Raft on a dedicated runtime; unset or `0` uses the shared runtime.
Set `RAFT_WAL_FSYNC_MS` to control WAL fsync: unset = no fsync, `0` = every append, `N > 0` = every N ms.

The OpenRaft minimal comparison below is reproduced from the upstream
[`openraft/benchmarks/minimal`](https://github.com/databendlabs/openraft/tree/main/benchmarks/minimal)
crate; it is not a local benchmark.

## Measurement scope

Each number below answers a different question. Do not compare one row to another without checking
its scope.

| Benchmark | Includes | Excludes | Load model | Timer / sampling | Variance |
|---|---|---|---|---|---|
| Live order-API (`scripts/bench_mm_latency.py`, liquidity-rs workspace) | HTTP API through ingress: state/book/assets/events/options reads, 16-worker state/event polls, sequential place/amend/cancel bind cycles and 10-order batches | Engine-internal Raft/WAL details (see BFF hop rows); WAN latency; cold starts | Closed-loop reads and writes; 16-worker concurrency bursts; `trade_sim` paused | `perf_counter_ns` per HTTP request, poll-only bind time, p50/p95/p99 plus BFF hop interval diffs | Single local venue run; HPA replicas/host scheduling vary tails; compare p50/p90 and rerun warm |
| `matchengine` | Order-book operations: sweep, rest, partial fill, IOC cancel, iceberg refill, amend, cancel; optional depth journal | HTTP, Raft, WAL, snapshots, market-data encoding/sink | Closed-loop, in-process | `Instant`, best-of-5 per round | Best-of-5 only; not a tail study |
| `book_replay` | `OrderBook` only: 100-level and single-level sweeps, deep cancels, BBO advancement and static BBO queries; clone/eviction outside the timed window | HTTP, Raft, WAL/snapshots, market-data feed, event construction, fees | Closed-loop, in-process; one pristine book per round | `Instant` per round; best-of-5 repeats, warm p50/p99, interleaved cold p50/p99 after a 64 MiB eviction sweep | 5-14% run-to-run; cold adds ~8-22%; 1k/20k cases differ in tree depth, not just order count |
| `book_replay --matrix` | Four calibrated standing-book shapes (static 20.9k orders/60 levels to flash-crash 240/210) with a 50k-op steady-state mix: 45% add, 43% cancel, 10% amend, 2% taker | HTTP, Raft, WAL/snapshots, market-data feed, event construction, fees, occupancy sampling in the timed pass | Closed-loop, in-process; 10 whole-replay trials per shape; initial book and fixture cloned outside the timer | `Instant` per whole replay; median, population stddev and CV; occupancy sampled every 64 ops in a separate untimed pass | Static CV 2-7% across runs; the other shapes are below 3%; not the external 2M-message flow |
| `replay_mix` | Deterministic 100,000-operation `OrderBook` stream: limit adds, icebergs, parked stops, cancels, amendments and market takers, with maker/taker fees on every order; whole-replay and per-operation timings | HTTP, Raft, WAL/snapshots, market-data feed, event construction, symbol/tick validation | Closed-loop, in-process; fixture generated at startup, book rebuilt per round | `Instant` per operation for the per-kind table; 20 whole-replay warm rounds plus 20 interleaved cold rounds after a 64 MiB eviction sweep | Four runs; whole-replay warm p50 within 5%, per-operation p50 within ~30%; p99 and max are host-noise sensitive |
| `apply_path` | `StateMachineStore::apply` only: blank, rest, cancel, fill and 128-request batch workloads; a counting global allocator reports heap calls and requested bytes | HTTP, Raft, WAL, snapshots, market-data tap, event-log reads, response serialization | Closed-loop, direct apply; 50k entries or 1k batches per workload | Counting allocator; per-entry averages | Requested bytes include realloc churn and are not a live-memory high-water mark |
| `e2e` `/write` | HTTP decode/validation, Raft proposal/commit, WAL append + `sync_data`, apply, response serialization; `--market-data` adds tap/processor/wire-encode sink; `--bff` drives a separate BFF process; `/latency/status` reports fixed-bucket per-hop histograms | Cross-node replication for single-node runs, external client network beyond loopback, real network market-data sinks | Sequential and concurrent bursts are closed-loop; `--duration --clients` is closed-loop; `--rate` is fixed-rate open-loop with an absolute schedule; `--burst` adds a timed microburst; `--ordering` measures public sink vs private response completion | `Instant` per request; P50/P90/P99/P99.9/max overall, by completion-second bucket and worst second; open-loop also reports dispatch lag and service latency; per-hop bucket snapshot diffs (upper bounds) | Medians/percentiles; runtime A/B uses four alternating runs, the 2026-11-06 rerun uses three; #67a runs are single local samples and open-loop tails include generator scheduling |
| `e2e` `/write_batch` | Same as `/write`, with 1–128 requests per Raft entry and one WAL fsync per entry | Same as `/write` | 200 sequential batches per size; 100 concurrent 32-order batches | `Instant` per batch | Medians of three runs per size; batch latency includes payload/apply growth |
| `cluster_e2e` | Four in-process loopback voters with a separate client runtime; HTTP `/write`/`/write_batch`, Raft 3/4 quorum replication over gRPC, WAL append without fsync, apply and response; per-voter `/latency/status` hop diffs (leader/follower apply, WAL, client write); optional client-count, write-admission and OpenRaft config sweeps | Cross-host network latency, independent machines, disk contention between nodes | 50 warm-up writes; 500 sequential, 200 batches/size, 100×32 concurrent batches, and a 1/8/64/256/1024/4096-client sweep; fresh rounds | `Instant` per request/batch; P50/P90/P95/P99/P99.9 and medians; per-voter per-hop bucket diff (upper bounds) | Two or three fresh rounds; high-concurrency tail is host-sensitive |
| `read_e2e` | Four in-process loopback voters with a separate client runtime; local `/read`, `/linearizable_read`, follower `/follower_read` and `/events`; ReadIndex, core lease and local-lease policies; 1/64 readers; read-only and mixed with an offered 2,000 writes/s | Cross-host network and clock skew; independent machines | 100 warm-up reads per endpoint; 2,000 reads/reader per case (200 for follower reads), 100-event pages, depth-20 local reads; two runs per policy | `Instant` per request; P50/P90/P95/P99/P99.9 and throughput | Two runs; read-only rows are stable, mixed rows depend on writer pacing |
| `feed_load` | Tokio tap, bounded queue, shadow book, wire encoding and processor drain with a null sink | JSONL/network sink I/O, Raft, HTTP | Offered-load generator at 50k/500k/2M fills/s | `Instant`; queue/drain counters | One run per target; no p99 table |
| `storage` | WAL append/read/reopen with 20k real order entries and 512 KiB segments; optional `async-wal` prototype | State machine, Raft, HTTP | Closed-loop, 100-entry batches | `Instant` | Five runs per mode; no tail study; async variance is high |
| `p0_bench duplicate` | State-machine duplicate-retry lookup over a 262k-event window | HTTP, Raft, WAL | 200 retries after one setup | `Instant`; mean/p50/p99/max | Single run; a single scheduling outlier moves the mean |
| `p0_bench read` | In-process node `/read orderbook_orders` with 100k orders and 8 concurrent writers | Cross-node replication; client-side parsing beyond bytes received | 2 readers x 10 large reads, writers in flight | `Instant`; read/write p50/p99/max | Single run; allocator/HTTP buffers affect peak RSS |
| `p0_bench read-page` | Six bounded console reads (`orderbook_bids/asks:200`, stops/orders page, counts and depth:200) over the same 100k-order node | Cross-node replication; client JSON parsing | 2 readers x 10 polls | `Instant`; p50/p99/max and response bytes | Single run; allocation is capped at 200 rows per response |
| `p0_bench snapshot` | `persist_snapshot` encode/write/fsync for 100k orders while 8 writers run | Raft snapshot shipping; cross-node replication | 8 writers, snapshot on the main benchmark task | `Instant`; writer p50/p99/max and snapshot duration | Single run; encode/fsync dominated |

Timer source is `std::time::Instant` throughout; there is no `rdtsc` or assumed CPU frequency.
Loopback HTTP and local disk are part of the measured path where stated. Run-to-run variance is
not a confidence interval; the e2e runtime A/B uses four alternating runs, and the four-node
cluster section reports three fresh rounds.

The book benches share `match_engine/benches/bench_support`: each round clones the state before
`Instant::now()` and drops the mutated state after the duration is recorded, so setup and teardown
are outside the timer. "Warm" means the clone immediately precedes the timed operation; "cold"
means a 64 MiB read-modify-write sweep runs between the clone and the timed operation. Warm and
cold rounds are interleaved in one time window: running all warm rounds first biased the warm pass
(early samples carried clock ramp-up and the cold pass inherited a boosted clock), which showed up
as cold p50 beating warm p50 on this host.

## Per-hop latency budget and tail/load-band study (#67a, 2026-12-22)

Measured on the reference Apple M4 (`arm64`) host with Rust `1.100.1`, release/bench profile,
loopback networking and no process pinning (macOS has no `sched_setaffinity`; `--pin` remains
Linux-only). Each row below is a single local engineering run, not a confidence interval or a
cross-host/PTP/passive-tap measurement. The existing single-node no-fsync `e2e` runs place the
node, load generator and (when enabled) a wire-encode/discard market-data sink in one process;
the four-node `cluster_e2e` runs place all four voters in one process; the BFF runs use separate
engine/BFF/ledger/dispatcher processes on loopback.

### Instrumentation and endpoints

`shared/service/src/latency.rs` provides lock-free, allocation-free fixed-bucket histograms
shared by the engine and the order BFF. Bucket 0 is zero, buckets 1..=7 are exact nanoseconds
1..=7, and each binary magnitude from 8 ns through `u64::MAX` has eight equal-width sub-buckets
(496 buckets total). Quantiles and interval maxima derived from buckets are inclusive upper
bounds (conservative; at 1 ms the bucket width is about 6%). Recorded hops:

| Hop | Includes | Nesting / notes |
|---|---|---|
| `http_edge`, `http_egress`, `http_total` | Engine JSON `/write` or `/write_batch` handler: validation/admission/stamp; response construction/serialization; whole handler | Excludes Actix request JSON extractor and HTTP framing; client-observed totals include them |
| `grpc_edge`, `grpc_egress`, `grpc_total` | Engine `MatchEngineApi::Write`: postcard decode/validation/admission/stamp; result postcard encode; whole handler | Excludes HTTP/2 framing and protobuf envelope |
| `raft_client_write` | OpenRaft `client_write` wait: batching, replication/quorum, WAL wait, commit/apply wait | Contains WAL/apply/transport; per-request view includes queueing behind in-flight work |
| `raft_append_rpc` | Unary Raft `AppendEntries` gRPC handler | Stable OpenRaft replication uses `AppendStream`, so this stayed at 0 in the cluster run below |
| `wal_append`, `wal_fsync` | Durable WAL append batch (encode, write, optional immediate fsync); each `sync_data` call | `wal_append` contains `wal_fsync` when fsync is per-append |
| `sm_apply` | One Raft entry's state-machine apply: lock wait, matching/response, event sink and market-data tap enqueue | Recorded on leader and follower applies; contains tap time |
| `market_data_tap`, `market_data_process`, `market_data_publish` | Tap `try_send`; one processor ingest (shadow book, bars, emits); one sink publish/encode call | `market_data_process` contains sink publish calls; sink is wire-encode+discard in the engine runs |
| `bff_total` | Order BFF `DemoApp::place`/`place_batch` through backend submission | Excludes HTTP extractor/serialization |
| `bff_engine_write` | BFF client-side gRPC `Write` attempt | Includes BFF gRPC channel/tonic overhead plus engine `grpc_total`; absent in ledger-only mode (the dispatcher writes) |
| `bff_ledger` | BFF spot-ledger submit RPC (`Submit`/`SubmitBatch`: reserve, bind, amend, cancel, reject) | One observation per ledger command RPC; a ledger placement records reserve and bind separately |
| `bff_outbox_wait` | BFF ledger-only wait for the dispatcher/outbox to resolve a mutation | Includes the ledger `WaitOrders`/applied-sequence wait (formerly adaptive ledger polling 250 µs→1 ms then 2/5/10 ms) and the dispatcher claim/engine-write/bind path; measured on the initial #67a cadence, then re-measured after #67f |

Engine `GET /metrics` adds a `latency` object with per-hop count, sum, mean, max and
P50/P90/P99/P99.9 (bucket upper bounds). Engine `GET /latency/status` returns cumulative bucket
counts for interval diffs. The order BFF `GET /metrics` exposes
`order_latency_nanoseconds{hop,quantile}`, `order_latency_max_nanoseconds{hop}` and
`order_latency_count_total{hop}` for the BFF hops; BFF `GET /latency/status` returns the full
bucket snapshot. Benchmarks subtract consecutive snapshots instead of resetting a live node.

### Reproduce

```shell
# Single-node no-fsync engine, HTTP and gRPC edges, market-data wire-encode sink,
# 1-second buckets, 200-request microburst and worst-second summary:
cargo bench --manifest-path match_engine/Cargo.toml --bench e2e --locked -- \
  --duration 12 --clients 64 --rate 5000 --burst 200 --burst-at-ms 6000 --market-data
cargo bench --manifest-path match_engine/Cargo.toml --bench e2e --locked -- \
  --duration 12 --clients 64 --rate 5000 --burst 200 --burst-at-ms 6000 --market-data --grpc

# Matched-load 200 writes/s: every-append fsync vs no fsync:
RAFT_WAL_FSYNC_MS=0 cargo bench --manifest-path match_engine/Cargo.toml --bench e2e --locked -- \
  --duration 10 --clients 8 --rate 200 --burst 20 --burst-at-ms 5000 --market-data
cargo bench --manifest-path match_engine/Cargo.toml --bench e2e --locked -- \
  --duration 10 --clients 8 --rate 200 --burst 20 --burst-at-ms 5000 --market-data

# Public-vs-private publication ordering (injected recording sink):
cargo bench --manifest-path match_engine/Cargo.toml --bench e2e --locked -- \
  --ordering --ordering-count 200

# Four in-process no-fsync voters, per-voter per-hop histogram diff:
cargo bench --manifest-path match_engine/Cargo.toml --bench cluster_e2e --locked -- \
  --rounds 1 --concurrency-only --clients 8,64

# BFF loads against a separately started local stack (see stack recipes below):
cargo bench --manifest-path match_engine/Cargo.toml --bench e2e --locked -- \
  --bff http://127.0.0.1:24510 --bff-target spot --bff-user 1 \
  --bff-engine http://127.0.0.1:24501 --duration 12 --clients 64 --rate 5000 \
  --burst 200 --burst-at-ms 6000
cargo bench --manifest-path match_engine/Cargo.toml --bench e2e --locked -- \
  --bff http://127.0.0.1:24900 --bff-target btcusdt --bff-user 1 \
  --bff-engine http://127.0.0.1:24901 --duration 8 --clients 32 --rate 500 \
  --burst 50 --burst-at-ms 4000
```

BFF stack recipes: for the inline spot path, build/start the engine and BFF release binaries;
run the engine with `RAFT_WAL_FSYNC_MS=60000` (periodic 60 s policy; it permits a single voter
and does not append-fsync during the 12 s window), `POST /init` with `[]`, configure symbol 1
with 2 price/2 quantity decimals and 0.01 tick/lot via `/write`, then start the BFF with
`--addr 127.0.0.1:24510 --engine 127.0.0.1:24501 --engine-id 1` (legacy `spot` target, inline
mode because no ledger is configured). For the ledger/outbox path, start the spot ledger
(`ledger --id 1 --api-addr 127.0.0.1:27800 --raft-addr 127.0.0.1:27801 --data-dir <dir>
--instance-prefix spot --wal-sync false --init`), seed user 1 with `BTC=10` and `USDT=1000000`,
start the engine with symbol 1 (8 base/2 quote decimals, 0.01 price tick, 0.0001 lot), start
`dispatcher --ledger-addr 127.0.0.1:27800 --engine "11=127.0.0.1:24901=1" --poll-ms 25`, write a
targets file for target `btcusdt` with `product:"spot"`, `ledgerAddr:"127.0.0.1:27800"`,
`ledgerTarget:11`, and start the BFF with `--addr 127.0.0.1:24900 --targets <file>
--order-wait-ms 30000` (ledger-only mode). The optional `scripts/bench_order_system.py load`
subcommand also drives the BFF and prints 1-second buckets plus hop diffs; it is Python/httpx
single-threaded and becomes client-bound before these Rust-driven rates.

### Engine HTTP edge, no fsync, 5,000 offered writes/s

12 s, 64 pre-connected clients, 200-request microburst at +6 s, market-data enabled with a
wire-encode+discard sink. All 60,168 requests completed (no rejects/failures); the open-loop
client latency includes generator dispatch lag (measured separately), while service latency
excludes it.

| Measure | P50 | P90 | P99 | P99.9 | Max |
|---|---:|---:|---:|---:|---:|
| Client open-loop + burst (scheduled send → completion) | 3.09 ms | 4.30 ms | 5.47 ms | 12.86 ms | 13.14 ms |
| Client service (actual send → completion) | 1.43 ms | 2.44 ms | 3.57 ms | 5.22 ms | 7.56 ms |
| Generator dispatch lag (scheduled → actual send) | 1.64 ms | 2.16 ms | 2.54 ms | — | 4.57 ms |
| Microburst service (200/200 accepted) | 8.55 ms | 9.11 ms | 9.83 ms | 10.04 ms | 10.04 ms |

Engine hop histograms over the load window (`max<=` is the bucket upper bound; nested hops are
not additive):

| Hop | Count | P50 | P90 | P99 | P99.9 | Max<= | Mean |
|---|---:|---:|---:|---:|---:|---:|---:|
| `http_edge` | 60,168 | 767 ns | 1.66 µs | 9.21 µs | 294.9 µs | 1.57 ms | 1.97 µs |
| `http_egress` | 60,168 | 3.07 µs | 6.65 µs | 14.3 µs | 65.5 µs | 590 µs | 3.82 µs |
| `http_total` | 60,168 | 720.9 µs | 1.31 ms | 1.97 ms | 4.72 ms | 5.24 ms | 807.8 µs |
| `raft_client_write` | 60,168 | 720.9 µs | 1.31 ms | 1.97 ms | 4.72 ms | 5.24 ms | 801.5 µs |
| `wal_append` | 2,884 | 45.1 µs | 114.7 µs | 196.6 µs | 426.0 µs | 3.15 ms | 53.4 µs |
| `sm_apply` | 60,168 | 895 ns | 2.05 µs | 13.3 µs | 49.2 µs | 180.2 µs | 1.46 µs |
| `market_data_tap` | 60,168 | 43 ns | 175 ns | 895 ns | 1.92 µs | 131.1 µs | 110 ns |
| `market_data_process` | 60,168 | 511 ns | 1.28 µs | 4.61 µs | 36.9 µs | 393.2 µs | 792 ns |
| `market_data_publish` | 120,938 | 175 ns | 351 ns | 1.15 µs | 13.3 µs | 393.2 µs | 213 ns |

One-second completion buckets (latency is scheduled send → completion):

| Second | Accepted | P50 | P90 | P99 | P99.9 | Max |
|---:|---:|---:|---:|---:|---:|---:|
| 0 | 4,928 | 3.27 ms | 4.38 ms | 5.09 ms | 5.47 ms | 5.52 ms |
| 1 | 5,056 | 2.84 ms | 4.24 ms | 5.19 ms | 5.57 ms | 5.63 ms |
| 2 | 4,992 | 3.25 ms | 4.50 ms | 5.34 ms | 5.54 ms | 5.56 ms |
| 3 | 4,992 | 3.23 ms | 4.20 ms | 4.93 ms | 5.19 ms | 5.22 ms |
| 4 | 4,992 | 3.05 ms | 4.26 ms | 4.90 ms | 5.38 ms | 5.44 ms |
| 5 | 4,992 | 3.37 ms | 4.39 ms | 5.02 ms | 5.19 ms | 6.20 ms |
| 6 (burst) | 5,192 | 2.98 ms | 4.89 ms | 12.88 ms | 13.09 ms | 13.14 ms |
| 7 | 4,992 | 3.21 ms | 4.40 ms | 5.48 ms | 5.62 ms | 5.63 ms |
| 8 | 4,992 | 3.11 ms | 4.03 ms | 6.66 ms | 7.88 ms | 8.54 ms |
| 9 | 5,056 | 2.92 ms | 3.98 ms | 5.30 ms | 6.19 ms | 6.22 ms |
| 10 | 4,992 | 2.85 ms | 4.11 ms | 4.82 ms | 4.99 ms | 5.02 ms |
| 11 | 4,992 | 3.26 ms | 4.31 ms | 6.74 ms | 7.33 ms | 7.47 ms |

The worst second by P99 was second 6 (the microburst second: 5,192 accepted, P99 12.88 ms,
P99.9 13.09 ms, max 13.14 ms). The next second recovered to P99 5.48 ms; the later seconds 8
and 11 (P99 6.66/6.74 ms) did not show sustained degradation. Attribution from the nested hops:
HTTP validation/egress are microseconds; state-machine apply is sub-microsecond at P50 with
P99.9 49 µs; the three market-data hops are sub-microsecond at P50 and P99 4.6 µs or less;
the critical path is `raft_client_write` (consensus/queueing wait, containing 2,884 batched WAL
appends for 60,168 entries, about 21 entries per append; WAL P50 45 µs without fsync).

### Engine gRPC edge, no fsync, 5,000 offered writes/s

Same 12 s/64-client/200-burst/market-data shape over the gRPC `MatchEngineApi::Write` path:

| Measure | P50 | P90 | P99 | P99.9 | Max |
|---|---:|---:|---:|---:|---:|
| Client open-loop + burst | 3.97 ms | 5.30 ms | 6.60 ms | 7.54 ms | 7.76 ms |
| Client service | 1.90 ms | 3.12 ms | 4.26 ms | 5.55 ms | 6.01 ms |
| Generator dispatch lag | 2.00 ms | 2.72 ms | 2.91 ms | — | 3.19 ms |
| Microburst service (200/200 accepted) | 5.31 ms | 5.72 ms | 5.95 ms | 5.97 ms | 5.97 ms |

| Hop | Count | P50 | P90 | P99 | P99.9 | Max<= | Mean |
|---|---:|---:|---:|---:|---:|---:|---:|
| `grpc_edge` | 60,168 | 575 ns | 1.41 µs | 3.58 µs | 18.4 µs | 459 µs | 765 ns |
| `grpc_egress` | 60,168 | 1.54 µs | 3.33 µs | 6.66 µs | 24.6 µs | 164 µs | 1.84 µs |
| `grpc_total` | 60,168 | 491.5 µs | 917.5 µs | 1.70 ms | 4.19 ms | 4.72 ms | 543.1 µs |
| `raft_client_write` | 60,168 | 458.8 µs | 917.5 µs | 1.70 ms | 4.19 ms | 4.72 ms | 540.0 µs |
| `wal_append` | 13,549 | 18.4 µs | 45.1 µs | 81.9 µs | 229.4 µs | 3.67 ms | 23.8 µs |
| `sm_apply` | 60,168 | 1.02 µs | 2.82 µs | 11.3 µs | 28.7 µs | 262.1 µs | 1.60 µs |
| `market_data_tap` | 60,168 | 87 ns | 319 ns | 895 ns | 2.82 µs | 41 µs | 146 ns |
| `market_data_process` | 60,168 | 639 ns | 1.54 µs | 3.84 µs | 18.4 µs | 197 µs | 879 ns |
| `market_data_publish` | 120,938 | 175 ns | 383 ns | 1.15 µs | 4.61 µs | 148 µs | 221 ns |

| Second | Accepted | P50 | P90 | P99 | P99.9 | Max |
|---:|---:|---:|---:|---:|---:|---:|
| 0 | 4,928 | 3.85 ms | 5.06 ms | 7.19 ms | 7.58 ms | 7.60 ms |
| 1 | 4,992 | 4.17 ms | 5.49 ms | 6.47 ms | 7.22 ms | 7.25 ms |
| 2 | 5,056 | 4.20 ms | 5.38 ms | 6.53 ms | 6.78 ms | 6.81 ms |
| 3 | 4,950 | 4.18 ms | 5.57 ms | 6.47 ms | 6.73 ms | 6.76 ms |
| 4 | 5,034 | 3.92 ms | 5.57 ms | 6.56 ms | 7.11 ms | 7.18 ms |
| 5 | 4,992 | 3.32 ms | 4.49 ms | 5.40 ms | 5.79 ms | 5.81 ms |
| 6 (burst) | 5,192 | 4.08 ms | 5.27 ms | 7.04 ms | 7.54 ms | 7.56 ms |
| 7 | 4,992 | 3.96 ms | 5.18 ms | 6.49 ms | 6.61 ms | 6.66 ms |
| 8 | 4,992 | 4.19 ms | 5.64 ms | 6.79 ms | 7.18 ms | 7.19 ms |
| 9 | 5,056 | 3.63 ms | 5.24 ms | 6.31 ms | 6.48 ms | 6.51 ms |
| 10 | 4,992 | 3.73 ms | 4.97 ms | 7.40 ms | 7.72 ms | 7.76 ms |
| 11 | 4,992 | 4.30 ms | 5.55 ms | 6.88 ms | 7.59 ms | 7.66 ms |

Worst second by P99 was second 10 (P99 7.40 ms, P99.9 7.72 ms, max 7.76 ms); the microburst
second stayed at P99 7.04 ms. The gRPC application edge and egress hops are cheaper at P50 than
HTTP (`grpc_edge` 0.58 µs vs `http_edge` 0.77 µs; `grpc_egress` 1.54 µs vs 3.07 µs), and the
server `grpc_total` P50 is 491 µs vs `http_total` 721 µs. The single-channel gRPC client shape
showed higher client service/queueing P50 (1.90 ms vs 1.43 ms) and more, smaller WAL batches
(13,549 appends vs 2,884), so choose the transport by measured client shape rather than edge
parse cost alone.

### Matched-load WAL fsync A/B (200 offered writes/s)

Same workload for both rows: 10 s, 8 clients, 20-request microburst at +5 s, market-data enabled;
both accepted 2,012 requests with zero rejects/failures.

| Measure | `RAFT_WAL_FSYNC_MS=0` (every append) | unset (no fsync) |
|---|---:|---:|
| Client open-loop + burst P50/P90/P99/P99.9/max | 9.32 / 11.26 / 13.99 / 28.48 / 28.49 ms | 3.16 / 3.96 / 4.64 / 4.78 / 4.79 ms |
| Client service P50/P90/P99/P99.9/max | 7.74 / 9.13 / 12.52 / 26.08 / 26.09 ms | 0.69 / 1.11 / 1.57 / 1.72 / 1.74 ms |
| `raft_client_write` P50/P99/P99.9/max | 7.86 / 12.58 / 27.26 / 27.26 ms | 0.39 / 0.92 / 1.18 / 1.31 ms |
| `wal_append` count; P50/P99/P99.9/max | 448; 3.93 / 6.29 / 9.44 / 9.44 ms | 456; 49.2 / 180.2 / 360.4 / 360.4 µs |
| `wal_fsync` count; P50/P99/P99.9/max | 448; 3.93 / 6.29 / 9.44 / 9.44 ms | 0 |
| `sm_apply` P50/P99 | 1.28 µs / 15.4 µs | 1.54 µs / 18.4 µs |
| `market_data_publish` count; P50/P99 | 4,045; 223 ns / 2.30 µs | 4,045; 223 ns / 2.30 µs |

At this offered load the `wal_fsync` hop alone is P50 3.93 ms, essentially all of `wal_append`
(P50 3.93 ms) and the dominant part of the end-to-end tail; `raft_client_write` P50 7.86 ms
includes queueing behind an in-flight append in addition to the batch's own durability wait.
Apply and market-data publication stay sub-microsecond/microsecond. The fsync worst bucket was
second 9 (P99 28.48 ms); the no-fsync worst bucket was the burst second 5 (P99 4.78 ms).

### BFF spot path: inline engine write (5,000 offered requests/s)

Separate BFF process (legacy `spot` target, inline mode, no ledger) forwarding each order over
gRPC to a single engine process with `RAFT_WAL_FSYNC_MS=60000` (periodic 60 s policy; no
append fsync in the 12 s window), 64 clients, 200-request microburst at +6 s. All 60,168 orders
completed.

| Measure | P50 | P90 | P99 | P99.9 | Max |
|---|---:|---:|---:|---:|---:|
| BFF client open-loop + burst | 5.14 ms | 6.81 ms | 13.93 ms | 25.16 ms | 29.80 ms |
| BFF client service | 3.67 ms | 5.27 ms | 11.29 ms | 16.96 ms | 24.55 ms |
| BFF microburst service (200/200 accepted) | 17.43 ms | 21.20 ms | 23.85 ms | 24.61 ms | 24.61 ms |
| `bff_total` | 3.41 ms | 4.72 ms | 10.49 ms | 16.78 ms | 23.07 ms |
| `bff_engine_write` | 1.57 ms | 2.36 ms | 5.24 ms | 10.49 ms | 13.63 ms |
| engine `grpc_total` | 589.8 µs | 983.0 µs | 2.36 ms | 7.34 ms | 7.86 ms |
| engine `raft_client_write` | 589.8 µs | 983.0 µs | 2.36 ms | 7.34 ms | 7.86 ms |
| engine `wal_append` (10,226 appends) | 20.5 µs | 49.2 µs | 106.5 µs | 917.5 µs | 6.82 ms |
| engine `sm_apply` | 639 ns | 1.41 µs | 9.22 µs | 20.5 µs | 213 µs |

BFF 1-second buckets (client scheduled send → completion):

| Second | Accepted | P50 | P90 | P99 | P99.9 | Max |
|---:|---:|---:|---:|---:|---:|---:|
| 0 | 4,928 | 5.00 ms | 6.12 ms | 13.71 ms | 18.13 ms | 18.19 ms |
| 1 | 4,992 | 4.91 ms | 6.11 ms | 8.29 ms | 11.08 ms | 11.11 ms |
| 2 | 4,992 | 5.01 ms | 5.88 ms | 8.31 ms | 9.03 ms | 9.11 ms |
| 3 | 5,045 | 5.35 ms | 6.83 ms | 14.09 ms | 14.89 ms | 16.04 ms |
| 4 | 5,003 | 6.29 ms | 9.47 ms | 12.63 ms | 13.89 ms | 20.85 ms |
| 5 | 4,992 | 6.37 ms | 10.09 ms | 23.98 ms | 27.02 ms | 29.80 ms |
| 6 (burst) | 5,192 | 5.39 ms | 6.97 ms | 23.87 ms | 27.10 ms | 27.15 ms |
| 7 | 4,992 | 4.82 ms | 5.48 ms | 6.09 ms | 6.36 ms | 6.43 ms |
| 8 | 4,992 | 5.00 ms | 5.77 ms | 6.53 ms | 9.02 ms | 9.05 ms |
| 9 | 4,992 | 5.01 ms | 5.83 ms | 8.87 ms | 9.74 ms | 9.76 ms |
| 10 | 4,992 | 4.91 ms | 5.55 ms | 8.05 ms | 8.63 ms | 8.69 ms |
| 11 | 5,056 | 4.89 ms | 5.62 ms | 7.01 ms | 8.49 ms | 8.58 ms |

Worst second by P99 was second 5 (P99 23.98 ms, P99.9 27.02 ms); the burst second 6 was close
(P99 23.87 ms), and second 7 recovered to P99 6.09 ms. `bff_total` minus `bff_engine_write`
(P50 ~1.8 ms) is BFF request validation/symbol-config lookup/response preparation, not a single
hop; `bff_engine_write` includes BFF gRPC channel/tonic overhead on top of engine `grpc_total`
(590 µs P50). Engine `wal_append` is batched (10,226 appends for 60,168 writes) and apply is
~0.6 µs P50; the BFF and client queueing dominate this path.

### BFF spot path: ledger reservation + outbox (500 offered requests/s; historical poll-cadence run)

Separate processes: spot ledger (`--wal-sync false --init`, user 1 seeded), single engine
(`RAFT_WAL_FSYNC_MS=60000`), dispatcher (`--poll-ms 25`), and BFF in ledger-only mode
(`--order-wait-ms 30000`). 8 s, 32 clients, 50-request microburst at +4 s; all 4,018 orders
completed (no rejects/failures).

| Measure | P50 | P90 | P99 | P99.9 | Max |
|---|---:|---:|---:|---:|---:|
| BFF client open-loop + burst | 15.84 ms | 26.91 ms | 35.00 ms | 40.41 ms | 41.37 ms |
| BFF client service | 14.10 ms | 25.12 ms | 32.82 ms | 38.72 ms | 39.31 ms |
| BFF microburst service (50/50 accepted) | 15.12 ms | 25.99 ms | 26.42 ms | 26.42 ms | 26.42 ms |
| `bff_total` | 14.68 ms | 25.17 ms | 33.55 ms | 41.94 ms | 41.94 ms |
| `bff_outbox_wait` | 12.58 ms | 23.07 ms | 31.46 ms | 37.75 ms | 37.75 ms |
| `bff_ledger` (reserve/bind command) | 917.5 µs | 1.31 ms | 1.84 ms | 2.62 ms | 2.88 ms |
| engine `grpc_total` (dispatcher write) | 61.4 µs | 163.8 µs | 327.7 µs | 1.18 ms | 3.93 ms |
| engine `wal_append` | 5.12 µs | 18.4 µs | 73.7 µs | 655 µs | 3.41 ms |
| engine `sm_apply` | 1.66 µs | 5.12 µs | 12.3 µs | 18.4 µs | 36.9 µs |

`bff_engine_write` has no observations here because the dispatcher, not the BFF, calls the
engine in ledger-only mode; the engine hops appear from the dispatcher's writes. In this
historical fixture the outbox wait was dominated by the then 25 ms dispatcher poll cadence and
batch processing, not engine apply or WAL append. The current path uses `AwaitPending`
dispatcher wake-ups and adaptive BFF `GetOrder` polling; see the live order-API results at the
canonical 2026-12-27 tables (`bff_outbox_wait` p50 4.72 ms). One-second buckets: second 0 (480 accepted) P50/P99/P99.9/max 15.94/39.79/40.45/
40.45 ms; seconds 1–3 ~15.8–15.9 ms P50, P99 27.9–39.6 ms; burst second 4 (530 accepted) P50/P99/
P99.9/max 15.88/39.51/39.72/39.74 ms; through second 7 P50 15.7–15.9 ms, P99 ~28–29 ms. Worst
second by P99 was second 0 (P99 39.79 ms).

### Public-vs-private publication ordering

`e2e --ordering --ordering-count 200` sends 200 sequential non-crossing orders through the real
apply → tap → processor path with an injected `MarketDataSink` that records `Instant` per
published message; the private completion is measured when `MatchEngineClient::write` returns
after the HTTP response. All 200 orders paired; 604 public messages were recorded.

| Pairing | Pairs | Public first | Private first | Median (public − private) | P90 | P99 | Min | Max |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Earliest public frame (any stream) | 200 | 200 (100%) | 0 | −36.58 µs | −32.75 µs | −31.42 µs | −95.79 µs | −31.04 µs |
| Lifecycle frame | 200 | 200 (100%) | 0 | −36.38 µs | −32.58 µs | −31.21 µs | −94.92 µs | −30.88 µs |

Private response latency was P50/P90/P99/P99.9/max 117.8/131.4/192.3/413.8/413.8 µs; engine
hops were `raft_client_write` P50 49.2 µs/P99 90.1 µs, `sm_apply` P50 0.831 µs/P99 4.61 µs,
`market_data_tap` P50 87 ns, `market_data_process` P50 479 ns/P99 1.79 µs and
`market_data_publish` P50 43 ns/P99 319 ns. Ordering in this idle single-node loopback sample
is public-first because apply enqueues the tap before sending the private responder and the
processor drains promptly; it is same-process monotonic timing, not a wire/passive-tap result,
and does not test mass-quote/fan-out or overloaded ordering (see #67b).

### Replica/voter A/B symmetry

`cluster_e2e --rounds 1 --concurrency-only --clients 8,64` (four in-process loopback voters,
no fsync, shared process). Client sweep: 8 clients accepted 2,000 at 18,335 writes/s, P50/P90/
P99/P99.9 408.4 µs / 535.5 µs / 706.3 µs / 3.43 ms; 64 clients accepted 1,984 at 55,164
writes/s, P50/P90/P99/P99.9 1.09 ms / 1.48 ms / 1.83 ms / 1.96 ms.

Per-voter hop diffs over the workload window:

| Voter | `raft_client_write` P50/P99/P99.9 | `wal_append` n; P50/P99/P99.9/max<= | `sm_apply` P50/P99/P99.9/max<= |
|---|---:|---:|---:|
| 1 (leader) | 458.8 µs / 1.18 ms / 3.41 ms | 1,272; 6.66 µs / 45.1 µs / 245.8 µs / 2.88 ms | 479 ns / 9.22 µs / 30.7 µs / 65.5 µs |
| 2 (follower) | — | 539; 8.19 µs / 61.4 µs / 2.88 ms / 2.88 ms | 511 ns / 7.17 µs / 18.4 µs / 36.9 µs |
| 3 (follower) | — | 541; 8.19 µs / 61.4 µs / 2.88 ms / 2.88 ms | 511 ns / 6.66 µs / 24.6 µs / 81.9 µs |
| 4 (follower) | — | 541; 9.22 µs / 61.4 µs / 90.1 µs / 90.1 µs | 511 ns / 6.14 µs / 15.4 µs / 49.2 µs |

Voters 2 and 3 (equivalent followers) are symmetric at P50/P99 for `wal_append` and apply P50;
voter 4's `wal_append` P99/99.9 is lower on this run (61.4/90.1 µs) while voters 2/3 share one
2.88 ms bucket outlier; leader apply is slightly faster at P50 than followers (479 ns vs 511 ns)
and has the client-written HTTP hops (`http_edge` P50 1.54 µs, P99 13.3 µs; `http_total` P50
458.8 µs). No systematic voter asymmetry is visible in this single round; one outlier bucket
and in-process scheduling mean this is a symmetry check, not a confidence interval. Unary
`raft_append_rpc` remained at 0 because OpenRaft's steady-state replication uses `AppendStream`.

### Scope and caveats

- **Clock source and path:** all timings use `std::time::Instant` (monotonic); BFF/engine/ledger
  are separate loopback processes and are not compared by subtracting cross-process clocks.
  Ordering uses one process's monotonic clock for the sink callback and HTTP client completion.
  There is no PTP/bounded clock sync, passive tap, eBPF or hardware timestamp, no multi-host or
  cross-zone hop, and no Deribit/exchange-side parity claim. Full external-clock/passive-tap
  evidence remains #10.
- **Timer-resolution and bucket resolution:** client samples are exact `Instant` durations;
  engine/BFF histogram quantiles and `max<=` are inclusive bucket upper bounds (the highest
  populated bucket for an interval diff, because cumulative max is not diffable). `max` in client
  tables and microburst tables is exact. Fixed buckets have ~6% width near 1 ms and coarser
  resolution at larger values.
- **Load model:** closed-loop and open-loop are separate (`e2e` prints service latency separately
  from dispatch lag in open-loop runs); single-run open-loop client tails include macOS timer/
  scheduler wakeup noise (dispatch lag P50 ~1.5–2 ms in these runs). No CPU pinning/isolation on
  this host. The node, generator and (for engine runs) sink share one process, so process CPU is
  node + generator. These are run-specific engineering baselines; use #67b for deterministic
  load-band regression gates and a separate load-generator process.
- **Coverage limits:** `e2e` defaults to single-node no-fsync unless `RAFT_WAL_FSYNC_MS` is set;
  the BFF stacks used a single-node engine with periodic 60 s fsync and ledger `--wal-sync false`
  to avoid requiring a four-voter group, so they are not durable or highly available. Market-data
  publish uses an in-process wire-encode+discard sink (not NATS/Aeron network I/O). `raft_append_rpc`
  is unary-only and was zero under stream replication. Public/private ordering and fsync A/B are
  small local samples; do not extrapolate P99.9 or exchange-parity claims from them.

## Production configuration decisions (2026-11-08)

The measurements support two production profiles. Choose one; do not combine a lossy WAL mode
with a single-voter deployment. The four-voter floor is part of the no-fsync contract.

### Profile A: maximum throughput (recommended for performance)

| Setting | Production choice |
|---|---|
| WAL durability | leave `RAFT_WAL_FSYNC_MS` unset (no fsync) |
| Voters | at least 4; the binary enforces this when fsync is disabled |
| Read policy | `local_lease` (the default) uses OpenRaft's caller-side lease cache; keep it when NTP/PTP keeps clock drift bounded and `/read-policy/status` shows lease hits, otherwise set `--read-policy read_index`. The core `lease` path remains available for comparison |
| Raft runtime | `RAFT_CORE_WORKERS` unset or `0` (shared runtime) |
| OpenRaft batching | defaults: `max_payload_entries=300`, `purge_batch_size=1`, `api_batch_linger_ms=0` |
| Write admission | 1,024 concurrent `/write` or `/write_batch` requests per node; `429` overflow; `512` is the tighter-tail option and `--max-inflight-writes 0` disables |
| Snapshots | defaults: every 100,000 log entries or 30 minutes |
| Async WAL | off (no `--async-wal`, no `async-wal` feature needed) |
| Build | default release profile; no LTO requirement |
| Market data | 8,192-frame queue, leader-only default, external sink for production |

The binary defaults implement this profile, including local-lease reads. Set `--read-policy read_index`
when the deployment cannot guarantee bounded clock drift.

Profile A is **lossy on an unclean crash**. The four-voter floor protects against one node losing
its unsynced tail; it does not protect against simultaneous failures or host power loss. Use
Profile B when acknowledged writes must survive those cases.
`test_failure.rs::four_voter_no_fsync_survives_leader_kill_and_tail_loss` exercises that contract
with real processes: it kills the leader, removes three tail records from its WAL, proves the
remaining three voters still commit, and waits for the restarted node to catch up.

Measured envelope: the four-node no-fsync cluster does **5,039 sequential writes/s**,
**114,484 writes/s at 512 pre-connected in-flight** (p99 5.76 ms), **99,330 writes/s at 1,024**
(p99 8.74 ms), **227,319 orders/s** for sequential 128-order batches and **216,163 orders/s** for
100 x 32 concurrent batches. The single-node no-fsync control is higher for sequential writes
(9,648/s) because there is no 3/4 quorum round trip; use the cluster rows for sizing.

Client shape: use `/write_batch` with 32-128 orders per entry. 128 maximizes throughput
(227k orders/s in the four-node cluster); 32-64 keeps batch latency lower. The server admits at
most **1,024** concurrent `/write` or `/write_batch` requests per node by default; excess requests
receive `429` and should be retried with backoff. Lower `--max-inflight-writes` to `512` for a
tighter tail at roughly 1,024 concurrent clients, or set it to `0` to disable rejection; tune the
value against the deployment load. The measured batch shape is 100 concurrent 32-order batches,
well below the gate. `apply` holds the state-machine lock for the whole batch, so do not exceed
the 128-request cap.

### Profile B: durable writes

Set `RAFT_WAL_FSYNC_MS=0`. Keep the same runtime, OpenRaft, snapshot, feed and build choices,
and use `/write_batch` for throughput. Single-node measurements: 262 sequential writes/s,
17.9k concurrent writes/s, 180.2k orders/s for 100 x 32 concurrent batches, sequential
p50/p99 3.9/5.0 ms. A four-node every-append run has not been measured; expect the quorum
round trip plus follower fsyncs to reduce these numbers.

### Rejected options

| Option | Measurement | Decision |
|---|---|---|
| `max_payload_entries=1,024` | 66.0k vs 90.6k writes/s at 256 | keep 300 |
| `purge_batch_size=1,024` with snapshots every 1,000 | 58.3k writes/s; snapshot-heavy control 60.3k | keep 1 and the 100k snapshot policy |
| `api_batch_linger_ms=1` | 37.4k writes/s, p99 19.75 ms | keep 0 |
| `RAFT_CORE_WORKERS=2` | 65.7k vs 90.6k at 256; paired A/B within noise; the 2026-11-10 single-worker A/B was also within noise | keep shared; use 2 only for isolation |
| Thin LTO + `codegen-units=1` | 77.8k vs 74.1k paired control, within host spread | keep the default profile |
| Async WAL | storage 6.6x, but e2e 18.3k vs 17.3k writes/s (noise) | keep off; not a request-path win |
| Fsync every 10 ms | 7,374 writes/s and 2.2-3.0 ms p99 | reject: dominated by both alternatives |
| Fsync every 100 ms | 9,495 writes/s vs 9,648 disabled; still lossy and no four-voter guard | not selected; use only with four voters and an accepted 100 ms loss window |
| Arena allocator (`bumpalo`) | 79-88% worse single-operation latency in the external review | keep inline buffers; do not adopt |
| Full-book `/read orderbook_orders` under load | p99 134 ms, 1.49 GiB peak RSS | legacy/diagnostic only; use the 200-row paged/side reads for console polling |
| Bounded console read (`p0_bench read-page`, 100k orders) | 308,766 bytes/poll, p50 11.95 ms / p99 16.38 ms for six reads | fixed 200-row pages; per-user pages cached by the BFF |
| Unbounded market-data queue | the 2M fills/s overload test relies on drops + `GAP` | keep the bounded 8,192 queue |

### Rules of thumb

- Local `/read` is the fast path and may be stale; `/linearizable_read` and `/events` use the
  read policy. Lease reads measured 2.17x/1.71x for `/linearizable_read` at 1/64 readers and
  1.46x/1.18x for `/events`; confirm fallback counters before relying on them.
- Do not use `--match-event-log` or `--market-data-log` as production feeds; they are node-local
  debug sinks. Use the replicated `/events` cursor or the Aeron market-data service.
- Keep `--max-events` at the default 262,144 unless the event window is deliberately sized; a
  larger window increases memory and snapshot cost. External consumers should follow `/events`.
- Re-run `cargo bench --bench cluster_e2e`, `read_e2e` and `e2e` on deployment hardware before
  treating these as capacity numbers; all cluster rows are four in-process loopback voters.

## Memory footprint (measured peak RSS)

Peak RSS measured with `/usr/bin/time -l` on the release bench binaries on 2026-11-01, running
the binaries directly so Cargo's own peak is not included. These are **whole-process** peaks,
including the benchmark driver, runtime, HTTP buffers and allocator retention; they are not
per-order estimates and should not be compared directly across processes.

| Workload | Peak RSS | What dominates the peak |
|---|---:|---|
| `matchengine` microbench | 603 MiB | 20k-order deep book plus per-round clones/allocations |
| `book_replay` | 604 MiB | 20k-order single-level book, 1k-level BBO book and per-round clones; allocator retention dominates |
| `e2e` write path | 176 MiB | Node + driver, ~51k resting orders/events, HTTP/JSON buffers |
| `feed_load` | 7 MiB | Queue and null-sink processor |
| `storage` | 15 MiB | 20k WAL entries and segment buffers |
| `p0_bench duplicate` | 163 MiB | 262k retained events and the state-machine book |
| `p0_bench read` | 1.49 GiB | 100k-order book plus 20 large `orderbook_orders` JSON responses; allocator retention and client buffers dominate |
| `p0_bench snapshot` | 171 MiB | 100k-order book plus snapshot capture/encode/write buffers |

The `p0_bench read` peak is a warning about large `/read` responses, not a per-order book cost.
Measure alternative layouts in dedicated processes before using memory as an adoption criterion. For per-order sizing, use the workload's own measured RSS delta or a dedicated
allocation profile; do not infer it from these whole-process peaks.

The bounded read path (#43b) caps a page at `MAX_ORDER_READ_PAGE = 200` and exposes
`orderbook_orders_page`/`..._by_owner`, stop pages, best-price `orderbook_bids`/`asks`,
`orderbook_order:<sequence>`, `orderbook_counts` and the existing capped `orderbook_depth:N`.
The order BFF now uses per-user pages for `/demo/api/state` and side pages for
`/demo/api/book` instead of cloning the full book. `p0_bench read-page` measured 20 polls at
p50 11.95 ms / p99 16.38 ms and 308,766 bytes/poll on the 100k-order fixture; the old full read
was 4.8 MB per response and 1.49 GiB peak RSS.

## Ledger 1M-account restart and soak (#43d)

Measured 2026-12-09 on the Apple-silicon development host with Rust 1.93.1, using the release
bench profile:

```sh
LEDGER_BENCH_USERS=1000000 LEDGER_BENCH_READS=200000 LEDGER_BENCH_WRITE_PAIRS=100000 \
  cargo bench --manifest-path ledger/Cargo.toml --features bench-support --bench accounts
```

The fixture creates one user account pair and one hold per user: 1,000,000 users,
**2,000,001 account rows**, **1,000,000 holds** and 2,000,000 applied commands. Each user receives
1,000 units and reserves 100. The benchmark then writes a full canonical snapshot (CRC header,
postcard body, `fsync` + directory sync), drops the in-memory state, reopens it through
`LedgerStateMachine::open` (read, CRC check, postcard decode and full `validate()`), and soaks the
restored state with account reads plus reserve/release writes.

| Phase | Result |
|---|---|
| Fixture setup (2M commands) | 313–453 ms |
| Snapshot size | 57,900,982 bytes (55.2 MiB) |
| Snapshot encode + write + fsync | 287–363 ms |
| Restart (read + CRC + decode + validate) | 381.8–420.8 ms |
| Soak reads (200,000 `account_view`) | p50 208 ns, p99 375–459 ns, max 47 µs–1.29 ms |
| Soak writes (200,000 reserve/release) | p50 208 ns, p99 459–625 ns, max 37–58 µs |
| Post-restart/post-soak state | 1,000,000 holds, 2,000,001 accounts (unchanged) |

Peak RSS is the whole-process `getrusage(RUSAGE_SELF).ru_maxrss` value: 786 MiB after fixture
setup, 924–927 MiB during snapshot encode/write, and 1,025–1,177 MiB after the restart. It includes
the benchmark driver, both the fixture and the canonical snapshot buffers, and allocator
retention; do not use it as a per-account estimate. Three runs differed mainly in the restart peak
(cold/warm allocator state) and tail latency; snapshot size and restart latency stayed within the
ranges above.

For system footprint planning, use **~0.4 KiB live heap per spot account row**, **0.8–1.0 KiB per
spot user with one active asset and one hold**, and **~58 B per user of snapshot**. Perp planning
uses **1.0–1.25 KiB per open position** and **0.2–0.3 KiB per perp collateral account row**; see
[`LEDGER_SCALE_DESIGN.md`](./LEDGER_SCALE_DESIGN.md#23-recommended-sizing-units). The current cell
is within the measured envelope, so the `#43c`/`#43e` implementation is deferred until a trigger in
that design is reached. The gRPC soak for the same 1M-account fixture is in
[`ORDER_SYSTEM_BENCH.md`](./ORDER_SYSTEM_BENCH.md#1m-account-ledger-grpc-soak-41d-2026-12-09)
(1M reads: p50 42.25 µs / p99 139.58 µs at one client; 100k deposits: p99 318–394 µs).

## Ledger zero-copy codec, buffer pool and dedicated runtime (#41c, 2026-12-22)

Measured on the Apple-silicon development host with Rust 1.100.1 and the release bench profile.
The shared `matchengine-ledger-kit` postcard wire shape is unchanged: every payload still starts
with the product version byte and the postcard body, and all wire/snapshot versions are unchanged.
The API protobuf envelope now keeps `bytes` fields as `bytes::Bytes` (`prost` `.bytes(".")`), so
tonic's decode buffer is sliced instead of copied into a `Vec`, while requests and responses use a
sharded bounded `BufferPool` whose `Bytes` owner returns the allocation when the RPC completes.
`raft_grpc` passes `Bytes` through the Raft/snapshot envelopes and slices snapshot chunks from the
shared `Arc<[u8]>` instead of copying each chunk into a new `Vec`.

`ledger/benches/wire.rs` (2M iterations per case, same binary; 33 B command / 29 B response,
98 B / 96 B JSON):

| Path | Before (#41c baseline) | After |
|---|---:|---:|
| postcard command encode | 16.4 ns | 13.5 ns |
| postcard command decode | 29.2 ns | 28.7 ns |
| postcard response encode | 19.0 ns | 17.2 ns |
| postcard response decode | 33.0 ns | 28.6 ns |
| prost `bytes = "vec"` envelope decode | — | 44.9 ns |
| prost `bytes = "bytes"` envelope decode | — | 11.0 ns |
| pooled `Bytes` command encode vs `Bytes::from(Vec)` | — | 44.9 vs 46.0 ns |

The in-process controls keep host variance visible: the legacy `to_extend` encoder measured
15.9–16.9 ns and the new direct-`Vec` postcard flavor 13.5–19.2 ns across two runs (the paired
clean run is 13.5 vs 15.9 ns in the table); the dominant zero-copy win is the 4.1x faster envelope
decode (44.9 -> 11.0 ns) plus removal of the client `Vec` clone/`to_vec` per retry, not the
postcard codec itself. The pool is sharded eight ways and bounded to 64 idle buffers / 256 KiB
each, so larger pages are released instead of retained and concurrent RPCs do not share one lock;
pooled `Bytes` measured 2–3% faster than `Bytes::from(Vec)` in the paired benchmark.

`ledger/benches/grpc_accounts.rs` (1,000,000 `GetAccount` reads, 100,000 `Submit(Deposit)` writes,
1M-account fixture, one voter, no WAL fsync, one client):

| Phase | Baseline | After (shared runtime) | After (`RAFT_CORE_WORKERS=2`) |
|---|---:|---:|---:|
| fixture setup | 631.76 ms | 561.99 ms | 498.44 ms |
| startup (`open_raft_api`) | 637.22 ms | 519.39 ms | 395.78 ms |
| `GetAccount` p50 / p99 | 54.08 / 279.71 µs | 43.88 / 149.33 µs | 37.75 / 111.54 µs |
| `GetAccount` RPS | 13,507 | 17,604 | 23,520 |
| `Submit(Deposit)` p50 / p99 | 114.25 / 391.67 µs | 89.88 / 367.75 µs | 94.13 / 306.75 µs |
| `Submit(Deposit)` RPS | 7,129 | 8,694 | 9,144 |

Snapshots stayed at 57,900,983 bytes and final state at seq 2,100,000 in all runs; runs are single
samples on the same host, not confidence intervals. The changes on the shared runtime cut read
p50/p99 by 19%/47% and write p50/p99 by 21%/6%; the dedicated 2-worker runtime cut read p99 a
further 25% (RPS +34%) with a small sequential write p50 trade-off, so unset/`0` keeps the shared
runtime default and `RAFT_CORE_WORKERS=2` is available for read-heavy cells or isolation. All four
ledger binaries use `matchengine-ledger-kit::runtime::build_raft`.

The same bench with `LEDGER_BENCH_GRPC_CLIENTS=8` (1M reads, 100k writes) gave:

| Phase (8 clients) | Shared runtime | `RAFT_CORE_WORKERS=2` |
|---|---:|---:|
| `GetAccount` p50 / p99 | 227.33 / 438.21 µs | 252.92 / 493.42 µs |
| `GetAccount` RPS | 34,040 | 30,529 |
| `Submit(Deposit)` p50 / p99 | 87.46 / 306.42 µs | 104.71 / 491.13 µs |
| `Submit(Deposit)` RPS | 9,688 | 7,354 |

At eight clients the shared runtime wins (read RPS +11.5%, write RPS +32%, lower tails), matching
the engine's dedicated-runtime A/B: keep shared as the default and use a dedicated runtime only for
isolation or the single-client read-heavy trade-off above.

## Options-ledger 100k/1M-position acceptance (#57)

Measured 2026-12-18 on the Apple M4 development host (10 cores, 25 GiB, Rust 1.93.1, release
bench profile) with `options_ledger/benches/positions.rs`: 128 contracts, 50% long / 50% short
open positions, 1M fixture 61.1 MiB canonical snapshot, 4,000 placement writes, 10,000 reads per
kind and four-reader lock contention. Full method and the live 146-contract BFF cold-cache /
worker-roll checks are in [`options/OPTIONS_LEDGER_ACCEPTANCE.md`](./options/OPTIONS_LEDGER_ACCEPTANCE.md).

| Check | 100k positions | 1M positions |
|---|---:|---:|
| Snapshot encode + write | 26.6 ms · 6.2 MiB | 206.9 ms · 61.1 MiB |
| Restore / rebuild / validate | 40.7 ms | 829.2 ms |
| State-machine snapshot total | 22.8 ms | 213.4 ms |
| Overlapping apply COW copy | 2.59 ms | 88–152 ms |
| `PlaceOptionIntent` apply p99, uncontended | 3.8 µs | 3.9 µs |
| `PlaceOptionIntent` apply p99, 4-reader contention | 42.2 µs | 35.7 µs |
| Apply lock wait p99, 4-reader contention | 32 µs | 28 µs |
| `positions_by_contract(128)` read p99 | 5.75 µs | 9.92 µs |
| `contract_risk` read p99 | 125 ns | 125 ns |
| Full 128-contract risk sweep | 25.7 ms | 313.9 ms |

## Order-book microbenchmarks

Best-of-5 per round; each scenario performs the operation 1,000 times unless
noted. These exclude HTTP, Raft, WAL and the feed.

| Scenario | Time per round |
|---|---:|
| Sweep 1k asks / 100 levels | 105.6 µs |
| Sweep 20k asks / 1 level | 2.538 ms |
| Rest 1k bids | 97.7 µs |
| Rest 1k bids + market-data journal | 100.3 µs |
| Partial fills 1k | 119.2 µs |
| IOC cancels 1k | 201.0 µs |
| Iceberg replenish 1k | 116.8 µs |
| Amend 1k | 130.8 µs |
| Cancel 1k | 148.1 µs |

The market-data journal adds about 2.6 µs to 1,000 rests, confirming that the
matching path does not pay for shadow-book derivation, encoding or sink I/O.

## Book-only replay benchmark

`cargo bench --bench book_replay` exercises `OrderBook` directly: no HTTP, Raft, WAL, snapshot
or market-data feed. Each case builds a pristine book once, clones it outside the timer, and
reports three views of one run: the historical best-of-5 mean-of-rounds, warm p50/p99 over all
per-round samples, and a cold p50/p99 with the caches evicted between clone and operation.

| Case | Workload per round | Warm best | Warm p50 | Warm p99 | Cold p50 | Best-case throughput |
|---|---|---:|---:|---:|---:|---:|
| Deep sweep, 100 levels | 1,000 asks resting 10 per level; one taker crosses all | 85.8 µs | 85.7 µs | 171.8 µs | 104.4 µs | 11.66M fills/s |
| Deep sweep, 1 level | 20,000 asks at one price; one taker crosses all | 2.258 ms | 2.319 ms | 2.856 ms | 2.512 ms | 8.86M fills/s |
| Cancel at depth | 5,000 bids across 50 levels, cancelled deepest-first | 254.7 µs | 256.7 µs | 322.6 µs | 311.8 µs | 19.63M cancels/s |
| BBO advance | 1,000 levels x 2 sides; cancel the best, then read bid/ask/spread | 98.2 µs | 97.5 µs | 153.9 µs | 114.7 µs | 20.37M advances/s |
| BBO query | 1,000,000 `spread()` calls against a 1,000-level book | 2.301 ms | 2.492 ms | 2.820 ms | 2.542 ms | 434.5M queries/s |

Warm p50 tracks best-of-5 within 9%, so the historical number is a fair summary of the typical
round; the p99 column is where the tail shows. The 1k-ask sweep has the widest tail (p99 2.0x p50)
because a 100-level tree is small enough that one preemption is a large fraction of the round; the
20k single-level sweep spreads the same work over 2.3 ms and its p99 is 1.2x p50. Cold p50 is
8-22% above warm for the destructive cases and ~2% above warm for the static BBO query, whose
working set is the tree edge rather than every node.

The two sweeps both cross every resting ask but differ in tree shape: the 100-level book keeps
each price subtree small, while the single-level book is one 20,000-entry sequence-ordered
tree, so per-fill cost rises. Cancels and BBO advancement pay `BTreeMap` removal plus best-level
lookups; static BBO queries repeatedly call `spread()`, which reads `first_key_value()` on each
side, so the 434M/s figure shows lookup is cheap relative to mutation. These are whole-round
times, not per-fill latency percentiles, and the benchmark is closed-loop.

Two consecutive runs on the same machine produced 84.7-85.8 µs best / 85.7-89.2 µs warm p50 for
the 100-level sweep, 2.26-2.50 ms / 2.32-2.49 ms for the single-level sweep, 255-267 µs /
257-271 µs for the deep cancels, 98-108 µs / 98-107 µs for BBO advancement and 2.30-2.59 ms /
2.49-2.85 ms for the 1M-query loop. Treat these as order-of-magnitude baselines, not exact
constants.

## Book occupancy scenario matrix (2026-11-10)

`cargo bench --bench book_replay -- --matrix` is the measurement envelope inspired by the 249-engine
FlashOne survey. It builds one `OrderBook` per regime from the survey's canonical seed-23 average
standing book, then replays a deterministic 50,000-operation steady-state mix over it:

| Scenario | Initial orders/levels | Mix | Purpose |
|---|---:|---|---|
| `static` | 20,900 / 60 | 45% add, 43% cancel, 10% amend, 2% taker | Deep book with many orders per level; nothing sweeps the tail |
| `normal` | 2,700 / 290 | same | Routine book with moderate depth |
| `wide-swing` | 1,300 / 830 | same | Many levels, one or two orders per level |
| `flash-crash` | 240 / 210 | same | Sparse book after a dislocation |

The mix is a book-only stress mix, not the survey's 2M-message flow: it keeps the order count
roughly constant so the four shapes stay comparable. Occupancy is sampled every 64 operations in a
separate untimed pass; the timed pass excludes fixture generation, the initial-book clone, occupancy
sampling and teardown. Each scenario runs 10 whole-replay trials and reports the median, population
standard deviation and coefficient of variation; the lowest median throughput is the worst case.

One representative run on this macOS host gave:

| Scenario | Avg orders/levels | Peak orders/levels | Median | Stddev | CV | Median M ops/s |
|---|---:|---:|---:|---:|---:|---:|
| `static` | 20,917 / 59.4 | 21,226 / 60 | 10.73 ms | 658 µs | 6.1% | 4.66 |
| `normal` | 3,090 / 282.1 | 3,558 / 290 | 7.33 ms | 123 µs | 1.7% | 6.82 |
| `wide-swing` | 1,771 / 711.5 | 2,180 / 830 | 7.07 ms | 108 µs | 1.5% | 7.07 |
| `flash-crash` | 432 / 176.1 | 621 / 210 | 6.34 ms | 75 µs | 1.2% | 7.88 |

The worst case is `static` at **4.66-5.00 M ops/s** across three runs (normal 6.82-7.01,
wide-swing 7.07-7.21, flash-crash 7.87-7.88). That is the expected direction:
the 20.9k-order book pays for the deep, dense level set on every cancel, amend and match, while the
sparse flash-crash shape runs about 1.7x faster. The external survey's 7.20 M/s result for this
repository is not directly comparable: it is a different workload, hardware and operation mix, and
this matrix deliberately isolates the price ladder rather than reproducing the full message flow.
The central number to compare over time is the worst-case median and its CV, not the leaderboard.

The manual Linux benchmark workflow (`.github/workflows/bench-linux.yml`) runs the pinned short and
sustained e2e passes and then the occupancy matrix, so a pinned-host envelope is captured without a
separate command. The regular `--check` mode still runs only the five case-level gates above.

### Historical book-only re-pin (2026-11-10 snapshot `ee07ba0`)

This superseded pin used production code `ee07ba0` (2026-11-10); the current-HEAD re-pin is in
the canonical section above. Later engine commits added indexed stop/peg paths and split the
engine modules, so do not use these rows as the current baseline. Three clean
`book_replay --matrix` runs with no other local nodes running gave:

| Scenario | Median | M ops/s (median) | Range M ops/s | CV |
|---|---:|---:|---:|---:|
| `static` | 13.58 ms | **3.68** | 3.62-4.23 | 2.0-5.5% |
| `normal` | 8.46 ms | 5.91 | 5.91-6.02 | 0.8-1.2% |
| `wide-swing` | 8.10 ms | 6.18 | 6.14-6.28 | 0.7-0.9% |
| `flash-crash` | 7.38 ms | 6.78 | 6.77-6.85 | 0.8-2.6% |

The worst-case `static` shape was **3.62-4.23 M ops/s** across runs (median 3.68) on that
historical snapshot. The earlier 4.66-5.00 M ops/s run above remains historical; the spread is
host/run variance, not a code change. The scope is a local 50k-operation occupancy envelope,
not the external 2M-message flow. The FlashOne survey still pins this repository at `5597532` and
reports 7.20 M ops/s; that number is not comparable to this matrix (different hardware, workload
and operation mix).

**Adapter decision: not published.** A FlashOne adapter would need to translate their client-id
cancel+reinsert `modify` (not our `Amend`), their ABI and their book-query semantics, and it would
need external maintenance in another repository. The maintained local baseline stays
`book_replay --matrix`, which reads the real `OrderBook` and is already run by the manual Linux
workflow. A third-party re-pin is the benchmark maintainer's call.

## Realistic-mix replay benchmark (2026-11-06)

`cargo bench --bench replay_mix` is the load analogue of `match_engine/tests/replay`: it replays a deterministic
100,000-operation fixture through `OrderBook` directly (no HTTP, Raft, WAL, snapshot or
market-data feed) and reports whole-replay percentiles plus per-operation p50/p99/max by operation
kind. The fixture is generated at startup from a fixed-seed LCG rather than checked in, so the
operation stream is identical across runs and machines.

| Operation | Count | Share | Warm p50 | Warm p99 | Max |
|---|---:|---:|---:|---:|---:|
| Limit add | 55,546 | 55.5% | 1.333 µs | 2.833 µs | 775.500 µs |
| Iceberg add | 9,903 | 9.9% | 1.375 µs | 2.834 µs | 15.583 µs |
| Stop add (parked) | 4,858 | 4.9% | 84 ns | 292 ns | 3.291 µs |
| Cancel | 9,928 | 9.9% | 625 ns | 2.041 µs | 7.667 µs |
| Amend | 9,757 | 9.8% | 292 ns | 666 ns | 11.125 µs |
| Market taker | 10,008 | 10.0% | 1.417 µs | 6.833 µs | 17.875 µs |
| **All operations** | **100,000** | **100%** | **791 ns** | **3.041 µs** | **775.500 µs** |

Whole replay: warm best 103.230 ms, warm p50 107.252 ms, warm p99 109.363 ms (**968,709 ops/s**
at the best round), cold p50 106.638 ms, cold p99 108.522 ms (n=20). Warm and cold rounds are
interleaved; at n=20 the nearest-rank p99 is the slowest round, so the per-operation table is the
stronger tail signal. Across four runs the whole-replay warm p50 was 107.25-112.32 ms (within 5%)
and per-operation p50 varied by up to ~30%; one noisy run produced a 182.6 ms warm p99 and a
10.1 µs per-operation p99, so treat p99 and max as host-noise sensitive.

Every order carries maker `0.0002` / taker `0.0005` fee rates, so fee computation is on every fill
path. The fixture is built to exercise the full lifecycle rather than to hit a target reject rate:
all 55,546 limit adds and 9,903 icebergs rest, all 4,858 stops park, and there are no rejections.
The takers produce 12,212 fills and elect 2,546 parked stops; 9,526 of the 9,928 cancel attempts
find a live order (the rest target an order already consumed by a fill or stop trigger), and all
9,757 amendments succeed.

The per-operation max is host-noise sensitive (a single 0.8-2.3 ms outlier moved between
operation kinds across runs); p99 is the useful tail. Market takers have the widest p99/p50 ratio
(~4.8x) because each taker may sweep several price levels and elect stop children, while parked
stops and amendments are single tree insertions and stay sub-microsecond at p99.

## Apply-path allocation benchmark (2026-11-10)

`cargo bench --bench apply_path` drives `StateMachineStore::apply` directly with a counting global
allocator. It covers blank entries, one-event rest/cancel/fill entries, and 128-request batches;
the blank and batch-blank cases isolate the harness and response allocations. Counts are heap
allocation calls per applied entry; bytes are the sum of requested sizes **including realloc
churn**, not live memory. The timer is not the gate here: the per-entry async apply harness
dominates it, so read the allocation columns.

The event path previously wrote fills/rests into an inline `SmallVec<[MatchEvent; 4]>`, but the
response then copied one event into a `Vec`. The 2026-11-10 change keeps one response event
(`SmallVec<[MatchEvent; 1]>`) inline; larger responses spill exactly like a `Vec`. The retained
event window, the per-request batch wrappers and the fill `Vec` still allocate.

We also tried `FillBuffer = SmallVec<[MatchResult; 1]>` for the sweep. It removed the fill
allocation, but enlarging `Outcome` and every `place_order` return by one `MatchResult` slowed the
book-only `replay_mix` whole replay from ~107 ms to ~185 ms (and was not worth it for apply_path).
It was reverted; the fill `Vec` stays.

| Workload | Before allocs/entry | After allocs/entry | Before bytes/entry | After bytes/entry |
|---|---:|---:|---:|---:|
| Blank | 0.00 | 0.00 | 0.0 | 0.0 |
| Rest, 1 event | 4.17 | 3.17 | 595 | 568.5 |
| Cancel, 1 event | 4.00 | 3.00 | 156 | 12.1 |
| Fill, 1 event | 5.00 | 4.00 | 2,012 | 2,380.1 |
| Batch blank, 128 requests | 1.02 | 1.02 | 381 | 597.1 |
| Batch rest, 128 x 1 event | 4.19 | 3.19 | 1,693 | 1,882.4 |

The single-entry rest/cancel rows drop one allocation per entry and the response bytes fall; the
fill row drops one allocation but its bytes rise slightly because the fill `Vec` still allocates
and the response header is larger. The batch rows keep the same shape but pay a larger
per-response header: each `MatchEngineResponse` now reserves room for one inline event even in an
all-blank batch, so the requested bytes rise. The allocation calls still fall for batch rest
(536,336 to 408,336), and the larger header is the deliberate trade for the cheaper common
single-event response.

Remaining allocations are the `BTreeMap` node on a rest, the fill `Vec` on a match, the
retained-event window growth, the legacy `value` sequence `String`, and harness/book-keeping
allocations. The market-data tap path still copies events into `TapFrame.events` when the tap is
enabled, and is not covered by this no-tap benchmark.

### 2026-11-26 follow-up: symbol config, peg indexes and trailing scratch

The order-book performance review (`docs/ORDER_BOOK_PERFORMANCE_REVIEW.md`) found that every mutating
apply cloned `SymbolConfig` (two owned `AssetId.code` strings), that `reprice_pegged()` walked the
whole ladder after every request, and that `observe_trade()` allocated a sequence vector per print.
All three are fixed and committed:

| Workload | 2026-11-10 allocs/entry | 2026-11-26 allocs/entry |
|---|---:|---:|
| Rest, 1 event | 3.17 | **1.17** |
| Cancel, 1 event | 3.00 | **1.00** |
| Fill, 1 event | 4.00 | **2.00** |
| Batch rest, 128 x 1 event | 3.19 | **1.19** |

`configured_symbol_for` now returns `&SymbolConfig` and `execute_order_with_symbol` accepts
`impl Borrow<SymbolConfig>`, so existing callers that pass an owned config still compile without a
clone. The call ceilings below were tightened accordingly.

Two new **informational** modes extend the same harness (the six standard rows remain the gate):

- `cargo bench --bench apply_path -- --peg` builds a 5,000-bid book and 5,000 measured Places, with
  0 or 32 pegged bids at the front. Before the fix the 0-peg row cost ~19 µs/entry on the full-ladder
  scan; after the `PegIndex` early-out it is 0.42–1.02 µs/entry. The 32-peg row fell from ~16–19 µs
  to 4.3 µs once `reprice_pegged` iterated only pegged keys, and its allocations fell from 5.17 to
  2.17 per entry. Event order is unchanged because the index keys use the same `BidKey`/`AskKey`
  ordering as the maps.
- `cargo bench --bench apply_path -- --trail` parks eight trailing stops and replays 5,000 prints.
  The reusable `trailing_scratch` buffer removes one allocation per print: 3.00 → 2.00 allocs/entry.

### 2026-11-26 follow-up: apply path

The [apply-path audit](./APPLY_PATH_PERFORMANCE_REVIEW.md) found that responses were built even for
entries with no openraft responder (every follower apply and WAL replay) and that a batch published
and flushed once per sub-request. Responses are now built only when a responder exists, batch
events are combined into one sink publish, and the market-data frame's event copy happens after the
state-machine lock is released.

| Workload | Before | After |
|---|---:|---:|
| Rest allocations/entry | 1.17 | **0.17** |
| Cancel allocations/entry | 1.00 | **0.00** |
| Fill allocations/entry | 2.00 | **1.00** |
| Batch rest allocations/entry | 1.19 | **0.21** |
| Batch rest requested bytes/entry | 1,875 | **1,141** |
| Batch blank allocations/entry | 1.02 | **0.01** |

Two more informational modes close measurement gaps: `cargo bench --bench apply_path -- --sink`
applies 128-request batches through `FileLogSink` (8.22 allocs/entry, 1.75 µs/entry) and
`--tap` applies entries with the market-data tap installed (3.17 allocs/entry, 0.46 µs/entry).
The allocation ceilings below were tightened again to protect these reductions. Idempotency keys
are now shared as `Arc<str>` (`--ids`: 3.32 → 2.32 allocs/entry, 900 → 742 bytes/entry), and
snapshot capture reserves the order vector once instead of building two temporary Vecs. The new
`--batch-peg` mode measures the remaining per-sub-request peg pass at 2.21 µs/entry versus
0.22 µs/entry without pegs; it is documented as open in the review because peg events belong to the
sub-request that produced them.

## Benchmark regression gate (2026-11-09)

CI job `bench-regression` runs three no-framework benchmarks in check mode. It is a regression
gate, not a capacity target: CI uses loose upper bounds so a shared runner does not fail on
scheduling noise, while a real algorithmic regression or an allocation-count increase fails.

`cargo bench --bench apply_path -- --check` enforces the measured 2026-11-10 allocation ceilings
for 50,000 single-entry applications or 1,000 128-request batches:

| Workload | Max allocation calls | Max requested bytes |
|---|---:|---:|
| Blank | 32 | 16,384 |
| Rest, 1 event | 10,000 | 30,000,000 |
| Cancel, 1 event | 2,000 | 1,000,000 |
| Fill, 1 event | 102,000 | 120,000,000 |
| Batch blank, 128 requests | 2,000 | 80,000,000 |
| Batch rest, 128 x 1 event | 32,000 | 250,000,000 |

The hot rows were tightened on 2026-11-26: measured totals are 8,335 / 0 / 100,000 / 1,000 /
27,336, with headroom for allocator differences between hosts. The blank row is a harness baseline,
not an engine workload: Linux CI has shown one-time runtime/toolchain lazy initialisations (up to
7 calls / 2,157 bytes after a toolchain refresh), so it has a fixed 32-call/16,384-byte allowance,
runs a full-length uncounted blank warm-up pass, and never gates per-entry engine allocation.
`book_replay --check` enforces warm p50/p99 bounds from
1 ms/5 ms (1k sweep) to 50 ms/100 ms (1M BBO queries), and `replay_mix --check` enforces
1 s/2 s for the whole warm replay. Those are roughly an order of magnitude above the recorded
M4 baseline. Cold passes remain reported but are not gated.

The pinned-core `e2e` pass is a separate, manual Linux run. `.github/workflows/bench-linux.yml`
(`Linux benchmark`, `workflow_dispatch`) selects the last available CPU, runs the short e2e suite
with `--pin`, then the 60 s / 500-client sustained pass. It has not been dispatched on this macOS
development host; the 2026-11-11 OrbStack container run in §"Linux container pinned pass" covers
the short pinned check on a Linux kernel, while the workflow remains the bare-metal/pinned-host
pass.

## End-to-end write path

Single node, HTTP JSON `/write`, including:

1. HTTP request decode and request validation
2. Raft proposal and commit
3. WAL append (and `sync_data` when fsync is enabled)
4. State-machine apply and order-book mutation
5. Response serialization and HTTP response

The table below uses the historical durable baseline `RAFT_WAL_FSYNC_MS=0` (fsync every
append). The default is now unset (no fsync); see [WAL fsync A/B](#wal-fsync-ab-2026-11-07)
for the current default and periodic modes.

It excludes cross-node network replication. The
[four-node no-fsync cluster](#four-node-no-fsync-cluster-2026-11-07) section adds
the 3-of-4 quorum round trip over gRPC.

| Measurement | Result |
|---|---:|
| Sequential writes | 500 |
| Sequential throughput | 262 writes/s |
| Mean latency | 3.81 ms |
| p50 latency | 3.96 ms |
| p95 latency | 4.66 ms |
| p99 latency | 5.17 ms |
| Max latency | 7.22 ms |
| Concurrent writes (1,000 in flight) | 17,245 writes/s |

The 2026-11-06 rerun reports the median of three runs. The per-run maxima varied
from 5.55 to 12.40 ms, so the max above is the median of those per-run maxima and
is not a stable tail estimate.

The gap between sequential and concurrent throughput is the expected batching
effect: sequential clients pay one WAL fsync per request, while concurrent
requests share append batches. Matching itself is measured separately above;
the single-node e2e path is dominated by HTTP plus durable append in every-append mode.

### Batch writes

`POST /write_batch` puts several requests in one Raft entry, so one WAL append
and `sync_data` covers the whole batch. Measured on the same machine with 200
sequential batches per size (orders never cross, so this measures commit/apply,
not matching):

| Batch size | Batches | Orders | Batches/s | Orders/s | Speedup vs size 1 | Batch mean | p50 | p99 |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 200 | 200 | 258 | 258 | 1.00x | 3.87 ms | 3.99 ms | 4.86 ms |
| 8 | 200 | 1,600 | 253 | 2,020 | 7.81x | 3.96 ms | 4.00 ms | 5.12 ms |
| 32 | 200 | 6,400 | 216 | 6,918 | 26.80x | 4.62 ms | 4.88 ms | 5.54 ms |
| 64 | 200 | 12,800 | 206 | 13,208 | 51.45x | 4.84 ms | 4.97 ms | 5.96 ms |
| 128 | 200 | 25,600 | 182 | 23,249 | 91.06x | 5.50 ms | 5.47 ms | 6.76 ms |

The same rerun measured 262 single `/write` requests/s. The size-1 `/write_batch`
path (258 orders/s) pays only the array envelope overhead; by size 128 the
per-order cost falls by roughly two orders of magnitude because the fsync is
amortized. Batch latency grows only from 3.87 ms to 5.50 ms as the payload and
apply work grow, so throughput scales close to the batch size.

With 100 concurrent 32-order batches (3,200 orders in flight), the same node
reached **139,323 orders/s** (4,354 batches/s), showing that concurrent batches
also coalesce into Raft append batches. These are single-node loopback numbers;
the [four-node no-fsync cluster](#four-node-no-fsync-cluster-2026-11-07) section
measures the quorum cost, while the WAL fsync amortization is unchanged. Keep
batches within the 128-request cap: `apply` holds the state-machine lock for the
whole batch.

### Sustained CPU profile (2026-11-09)

The short suite above lasts about 0.4 s warm, so instantaneous CPU bursts are easy
to miss in a dashboard or a lifetime-average `ps %cpu`, and a cold run averages
under 3% of a 10-core host. `--duration <seconds>` replaces the short suite with a
closed-loop sustained write load. `--clients <n>` sets the number of clients
(default 64) and requires `--duration`:

```text
cargo bench --bench e2e -- --duration 60 --clients 500
```

The mode pre-connects one keep-alive connection per client, then has every client
send one `/write` at a time until the deadline. It reports accepted/rejected/failed
counts, throughput, p50/p95/p99 and **process** CPU from `getrusage` (in-process
node plus load generator), both as a whole-run average and as one-second interval
samples. The workload places IOC Buy orders at 100.0 against an empty book, so no
order rests or fills and the book stays empty; it profiles the HTTP decode, Raft
propose/commit, WAL append, apply and event/response path, not matching sweeps.
WAL fsync is disabled, admission is unbounded and the snapshot timer is disabled,
but the default `LogsSinceLast(100_000)` policy still snapshots about every 100k
entries.

Apple M4 (10 logical cores: 4 performance + 6 efficiency), 25 GB RAM, macOS,
bench profile, one fresh run:

| Measurement | Result |
|---|---:|
| Clients | 500 pre-connected keep-alive connections |
| Duration | 60.01 s |
| Accepted / rejected / failed | 6,647,163 / 0 / 0 |
| Throughput | **110,760 writes/s** |
| p50 / p95 / p99 | 4.33 ms / 7.03 ms / 8.83 ms |
| Process CPU | **502.89 s = 8.38 cores** |
| Share of 10 logical cores | **83.8%** |

The one-second samples stayed between 7.48 and 8.71 cores after the first second,
with cumulative CPU settling at 8.38 cores and no downward trend over the run.
The dips (t=1 s, 7 s, 48 s, 53 s) are scheduler noise and snapshot/compaction
work, not a throughput collapse; the completed-run average is 110.8k writes/s.

An independent check against a **standalone release server** (port 24972, driven
by `ab -k -n 7000000 -c 500`) measured **80,466 writes/s**, p50 6 ms / p99 11 ms,
and **3.99 cores in the server process alone** (39.9% of 10 logical cores). The
`ab` process runs separately and is not included in that figure, so this is the
closest node-only measurement here. It used `RAFT_WAL_FSYNC_MS=1000` because the
binary sets `min_voters = 4` when the variable is unset; the single-node `/init`
therefore needs a non-default fsync mode to form a one-voter cluster. The
in-process run above additionally includes its own load generator, which explains
the higher 8.38-core figure.

CPU accounting for this benchmark:

- The node runs **inside the bench process** on `127.0.0.1:24002`. A separately
  started `matchengine-raft` binary receives no requests; monitoring it shows only
  idle CPU. Monitor the `e2e-*` bench process (or run the standalone server and
  drive it with an external load generator).
- `getrusage(RUSAGE_SELF)` covers every thread of the bench process, so the 8.38
  cores include the HTTP clients as well as the node. It is not an isolated
  node-only figure; compare it with the four-node `cluster_e2e` CPU runs, which
  also include all in-process nodes and clients.
- A percentage is only meaningful with its denominator: 8.38 cores is 83.8% of
  this 10-core host, but 13% of a 64-core host. Check whether the monitoring tool
  reports percent-of-one-core or percent-of-all-cores.
- `-- current` still selects the single-thread runtime. Sustained CPU on that path
  is bounded by one worker and is not comparable with the default multi-thread
  runtime.

### Open-loop write latency (2026-11-10)

`--rate <requests/s>` switches the sustained suite from closed-loop clients to a fixed-rate
open-loop schedule:

```text
cargo bench --bench e2e -- --duration 10 --clients 64 --rate 50000
```

Each client keeps an absolute per-client send schedule (`clients / rate` interval) and measures
latency from the **scheduled** send time, so queueing and generator lateness are not hidden. The
output separates three views:

- **open-loop**: completion minus scheduled send (the client-observed latency);
- **dispatch lag**: actual send minus scheduled send (the generator's scheduling error);
- **service**: completion minus actual send (the request path itself).

64 pre-connected clients, 10 s per row, WAL fsync disabled, one fresh node per row:

| Offered writes/s | Achieved writes/s | Open-loop p50 / p99 | Dispatch lag p99 | Service p50 / p99 | Process CPU |
|---:|---:|---:|---:|---:|---:|
| 10,000 | 9,993 | 3.49 / 5.87 ms | 2.93 ms | 1.82 / 3.70 ms | 1.44 cores |
| 30,000 | 29,987 | 1.63 / 3.25 ms | 2.31 ms | 0.55 / 1.24 ms | 3.01 cores |
| 50,000 | 49,975 | 1.51 / 3.02 ms | 2.33 ms | 0.57 / 0.97 ms | 3.98 cores |
| 80,000 | 79,952 | 1.39 / 11.73 ms | 10.93 ms | 0.63 / 1.12 ms | 6.58 cores |

The same 64-client **closed-loop** run for 10 s reached 89,714 writes/s at p50 693 µs / p99
1.33 ms and 7.33 cores. It offers more load than the 80k open-loop row because the server can
sustain it.

Repeat runs move the generator tail: one earlier 30k run showed a 29 ms scheduled p99 before the
next settled at 3.25 ms, and two 80k runs measured 11.73/11.21 ms, while the service p99 stayed
near 1.1 ms. Treat the open-loop tail as a load-generator observation unless a separate generator
process reproduces it.

**Coordinated-omission caveat.** Closed-loop tails hide queueing: when the server slows down, a
closed-loop client also sends less, so slow periods contribute fewer samples. The open-loop rows
fix the offered rate, but at 80k/s the p99 is dominated by **dispatch lag** (10.93 ms) while the
service p99 stays at 1.12 ms; the load generator, not the server, misses its schedule. macOS timer
granularity and the per-client catch-up loop contribute to that lag. Treat the open-loop number as
a client-observed envelope and the service columns as the server-path view; do not compare a
closed-loop p99 with an open-loop p99 without stating which one it is. A sustained tail study
should use a separate load-generator process (or host) before drawing server-capacity conclusions.

### Four-node no-fsync cluster (2026-11-07)

`cargo bench --bench cluster_e2e -- --rounds 3` starts four in-process voters on loopback
(HTTP 25101–25104, gRPC 26101–26104), initializes all four in one `/init`, disables WAL fsync and
runs three fresh clusters. Every node has its own storage, HTTP and gRPC listener; all four share
one process and the host CPU. Each round runs 50 excluded warm-up writes, then the same write and
batch workloads as the single-node e2e benchmark. The measured path is client → leader HTTP
`/write` → Raft 3-of-4 quorum replication over gRPC → WAL append without fsync → apply → response.

| Workload | 4-node no-fsync median | Range |
|---|---:|---:|
| Sequential `/write` | 5,039 writes/s | 4,637–5,378 |
| Sequential `/write` p50 | 186.75 µs | 182.67–206.42 µs |
| Sequential `/write` p95 | 288.33 µs | 233.96–304.92 µs |
| Sequential `/write` p99 | 368.88 µs | 260.92–457.71 µs |
| Concurrent `/write` (1,000 in flight) | 35,152 writes/s | 32,851–36,055 |
| Sequential `/write_batch`, 128 orders | 227,319 orders/s | 226,486–233,395 |
| Batch 128 p50 / p99 | 563.42 µs / 622.46 µs | 545.46–563.96 / 616.08–626.17 µs |
| Concurrent `/write_batch` (100 × 32) | 216,163 orders/s | 206,883–217,136 |

The single-node no-fsync control on the same host (`cargo bench --bench e2e`, three fresh runs)
measured 10,165 writes/s sequential (p50 87.46 µs, p99 166.96 µs), 33,831 concurrent writes/s,
310,338 orders/s at batch size 128 (p50 411.75 µs, p99 441.63 µs) and 223,406 orders/s for
100×32 concurrent batches.

| Workload | Single node, no fsync | 4-node no-fsync | Cluster change |
|---|---:|---:|---:|
| Sequential `/write` | 10,165 writes/s | 5,039 writes/s | -50% |
| Sequential p50 / p99 | 87.5 / 167.0 µs | 186.8 / 368.9 µs | 2.14x / 2.21x |
| Concurrent `/write` (1,000) | 33,831 writes/s | 35,152 writes/s | +3.9% (ranges overlap) |
| 128-order batch | 310,338 orders/s | 227,319 orders/s | -27% |
| 128-order batch p50 / p99 | 411.8 / 441.6 µs | 563.4 / 622.5 µs | 1.37x / 1.41x |
| 100×32 concurrent batches | 223,406 orders/s | 216,163 orders/s | -3.2% |

The sequential path pays one quorum round trip per write, so throughput is about half and the
p50/p99 are about 2.2x higher. Concurrent writes and batches pipeline enough replication to stay
within a few percent of the single-node control (the concurrent-write median was slightly higher,
but the ranges overlap). A 128-order batch still amortizes one quorum round trip across 128 orders,
so it retains about 73% of the single-node throughput. This is an in-process loopback cluster, not
four independent hosts: it covers the Raft quorum and gRPC transport cost, but not cross-host
network latency, independent machine failure or disk contention between nodes.

### Write concurrency and batching sweep (2026-11-08)

`cargo bench --bench cluster_e2e -- --rounds 2 --concurrency-only` starts the four-node no-fsync
topology on a server runtime and runs the write clients on a separate runtime. The sweep sets
`--max-inflight-writes 0`, so these rows measure the unbounded path; the default gate is
evaluated in [Write admission control](#write-admission-control-2026-11-09). Each client task
sends one request at a time; 1/8/64 clients send about 2,000 requests per case, 256 sends 1,792,
1,024 sends 1,024 and 4,096 sends 4,096. The table is the median of two fresh rounds.

| Clients offered | Writes/s | p50 | p95 | p99 |
|---:|---:|---:|---:|---:|
| 1 | 5,778 | 169.3 µs | 216.8 µs | 293.9 µs |
| 8 | 26,958 | 309.8 µs | 413.1 µs | 455.7 µs |
| 64 | 79,191 | 792.5 µs | 1.064 ms | 1.662 ms |
| 256 | **90,569** | 2.256 ms | 5.487 ms | 6.467 ms |
| 1,024 | 44,829 | 14.199 ms | 20.040 ms | 21.789 ms |
| 4,096 | 50,996 | 19.707 ms | 64.566 ms | 76.465 ms |

These rows start the timer before TCP connections are established, so the 1,024/4,096 cases are
connection-setup-bound rather than pure in-flight measurements. With `--preconnect`, the engine
sustains **116.9k writes/s at 512** in flight and **99.3k at 1,024** (p99 5.9/8.7 ms); see
[Write admission control](#write-admission-control-2026-11-09). Read the 1/8/64/256 rows as a
connection-storm baseline and use the pre-connected rows for capacity and tail sizing.

One-factor sweeps at the same topology. The rows are separate runs on the same host; compare
the shape and the p99 direction, not exact percentages.

| Variant | 256 writes/s (p99) | 1,024 writes/s (p99) | 4,096 writes/s (p99) | Decision |
|---|---:|---:|---:|---|
| Default: 300 / 1 / 0 / shared | 90.6k (6.47 ms) | 44.8k (21.79 ms) | 51.0k (76.47 ms) | baseline |
| `max_payload_entries = 1,024` | 66.0k (11.83 ms) | 42.5k (23.34 ms) | 49.5k (78.52 ms) | no win; keep 300 |
| `purge_batch_size = 1,024`, snapshot every 1,000 | 58.3k (12.74 ms) | 30.5k (34.77 ms) | 34.5k (125.04 ms) | no consistent win; keep 1 |
| `purge_batch_size = 1`, snapshot every 1,000 | 60.3k (12.23 ms) | 33.6k (29.03 ms) | 34.2k (136.02 ms) | snapshot-heavy control |
| `api_batch_linger_ms = 1` | 37.4k (19.75 ms) | 31.3k (31.05 ms) | 45.1k (82.11 ms) | severe regression; keep 0 |
| `RAFT_CORE_WORKERS = 2` | 65.7k (11.75 ms) | 42.1k (29.86 ms) | 46.8k (77.14 ms) | no consistent win; keep shared |
| Thin LTO + `codegen-units = 1` | 77.8k (12.33 ms) | 45.9k (21.36 ms) | 45.4k (93.90 ms) | within host spread; keep default |
| Paired default control for LTO | 74.1k (12.61 ms) | 40.2k (28.14 ms) | 40.8k (93.83 ms) | comparison control |

`api_batch_linger_ms` is a millisecond field, so the requested 100/500 µs values are not
representable; the smallest nonzero value is 1 ms, which already regressed throughput and tail.
A 100 ms run also exhausted ephemeral client ports, so it is not a usable configuration. The
default stays 0.

`purge_batch_size` only matters when snapshots run; the sweep used a deliberately aggressive
`LogsSinceLast(1,000)` policy so each round purged several times. That policy itself costs roughly
a third of the 256-client throughput; changing only the purge batch did not recover it. Keep the
production defaults 300/1/0 and the shared Raft runtime. The LTO A/B was within the host's
run-to-run spread and is not adopted.

Caveat: all four voters share one process and host. The 1,024/4,096 rows in this section include
TCP connection setup; the pre-connected sweep sets the real plateau at 512–1,024 in flight.

### Write admission control (2026-11-09)

Each node has a bounded in-flight gate for `/write` and `/write_batch`:
`--max-inflight-writes` (env `MATCHENGINE_MAX_INFLIGHT_WRITES`) defaults to **1,024**; `0`
disables rejection while still collecting counters. Excess requests return `429 Too Many
Requests` instead of queueing behind Raft/apply. `GET /admission/status` reports the limit,
current in-flight, peak, admitted and rejected totals. The limit counts requests, not orders: a
128-order `/write_batch` consumes one slot.

#### Pre-connected concurrency sweep

The earlier sweep started the timer before TCP setup and used one shared client, so a run offering
1,024 clients often had only a few hundred requests truly in flight and the 1,024/4,096 rows were
dominated by connection establishment. The `--preconnect` mode establishes one keep-alive
connection per client before the barrier and consumes response bodies, so latency measures request
queueing and apply work rather than handshakes.

Four-node no-fsync cluster, median of 3-4 fresh rounds, 256-2,048 pre-connected clients. Cells are
**admitted writes/s / p99**; a number in parentheses is the median rejected count, and bold
marks the highest admitted throughput in the row. Rejected requests are fast `429`s and are
excluded from the admitted latency. This is an open-loop burst: rejected requests are not
retried, so production clients should back off and retry.

| Pre-connected clients | Limit 0 | Limit 256 | Limit 512 | Limit 1,024 |
|---:|---:|---:|---:|---:|
| 256 | 97.9k / 3.65 ms | 91.9k / 3.89 ms | 97.5k / 4.00 ms | 96.3k / 3.79 ms |
| 512 | 116.9k / 5.92 ms | 85.6k / 5.99 ms (499) | **114.5k / 5.76 ms** | 111.2k / 5.96 ms |
| 1,024 | 96.5k / 9.42 ms | 73.2k / 5.66 ms (512) | 78.6k / 6.87 ms (452) | **99.3k / 8.74 ms** |
| 2,048 | **107.4k / 17.46 ms** | 80.8k / 14.36 ms (884) | 91.2k / 13.39 ms (704) | 83.3k / 14.12 ms (637) |

At 256 clients every limit is within run-to-run noise. At 512 clients the 256 gate rejects about a
third of the burst and drops to 85.6k admitted writes/s; the 512 and 1,024 gates admit the whole
burst at 111-117k with p99 near 6 ms. At 1,024 clients the 1,024 gate is effectively unbounded
(99.3k, p99 8.74 ms), while the 512 gate rejects about 44% and falls to 78.6k. At 2,048 clients
the unbounded path is fastest (107.4k) but has the worst tail (17.46 ms); the 512 gate cuts p99 to
13.39 ms at 91.2k admitted writes/s, and the 1,024 gate gives 83.3k at 14.12 ms.

**Default 1,024.** It admits the measured 512-1,024 throughput plateau and still bounds runaway
concurrency. Use **512** when clients expect roughly 1,024 concurrent requests and a p99 near 7 ms
is worth the open-loop goodput loss; use **0** only when clients back off and retry and the tail
target is loose. The old 256 default was based on the connection-storm sweep and is too low for
512+ real clients.

At 4,096 pre-connected clients the client runtime (four workers) becomes the bottleneck, so those
tail numbers are not server-sizing data: one round each measured 108.3k/27.2 ms unbounded,
96.9k/27.5 ms at 1,024, 87.9k/28.2 ms at 512 and 78.7k/24.6 ms at 256. Use the 256-2,048 rows
above and re-run on deployment hardware.

`/write_batch` stayed below the gate: 100 concurrent 32-order batches (3,200 orders) measured
**309,180 orders/s** with p99 **10.31 ms** unbounded versus **303,609 orders/s** with p99
**10.49 ms** at limit 256. At the 1,024 default the same shape is admitted without rejection. The
gate counts requests, not orders, so batch-heavy deployments should size the limit against the
orders they are willing to have in flight (1,024 x 128 orders is a large cap). A rejected request
is a fast `429`, not a queued request; clients should retry with backoff (the Rust client treats
429 as retryable).

### Read-path benchmark: ReadIndex vs lease (2026-11-08)

`cargo bench --bench read_e2e -- --policy both` starts the same four-node no-fsync topology on a
server runtime and runs the read clients on a separate runtime. The cluster is seeded with 2,000
resting orders; the local read is `orderbook_depth:20`, `/events` returns a 100-event page, and the
mixed cases offer 2,000 writes/s. Each case runs 2,000 reads per reader after 100 warm-up reads.
The table reports the median of two runs per policy; the read-only rows were stable, while the
mixed rows depend on how many paced writes actually completed.

| Read path | Readers | ReadIndex reads/s | Lease reads/s | Throughput gain | ReadIndex p50 / p99 | Lease p50 / p99 | p50 / p99 gain |
|---|---:|---:|---:|---:|---:|---:|---:|
| `/linearizable_read` | 1 | 8,092 | 17,559 | 2.17x | 119.7 / 243.6 µs | 54.9 / 83.9 µs | 2.18x / 2.90x |
| `/linearizable_read` | 64 | 30,232 | 51,777 | 1.71x | 317.2 µs / 3.847 ms | 91.5 µs / 1.155 ms | 3.46x / 3.33x |
| `/events` | 1 | 5,100 | 7,461 | 1.46x | 191.7 / 352.1 µs | 131.7 / 194.3 µs | 1.46x / 1.81x |
| `/events` | 64 | 32,979 | 38,856 | 1.18x | 1.768 / 4.366 ms | 1.584 / 3.552 ms | 1.12x / 1.23x |

The local `/read` baseline was unchanged, as expected: about 20k reads/s at one reader and
50-59k at 64 readers, with run-to-run noise larger than any policy difference.

The mixed cases show the same direction, but with more variance because the writer competes with
the readers. With one linearizable reader, throughput rose from 7,469 to 17,973 reads/s (2.41x)
and p50 from 122.1 to 48.0 µs (2.54x). At 64 readers, the mixed linearizable p50 fell from 338.6
to 91.1 µs (3.72x) while throughput gain ranged from 1.55x to 2.28x. Mixed `/events` improved
1.52x at one reader and 1.17x at 64; p50 improved 1.56x and 1.13x.

Lease hits were **100%** in both runs: 2,000/2,000 at one reader and 128,000/128,000 at 64 readers
for both `/linearizable_read` and `/events`; there were no fallbacks. This cluster has all four
nodes on one host, so the lease remained fresh and the fallback branch was not exercised. The
counters are implemented and unit-tested; a real deployment with clock drift should exercise the
fallback and report it through `GET /read-policy/status`.

These gains are smaller than the upstream 90.4x/3.9x local-lease result because the original
alpha.37 `ReadPolicy::LeaseRead` baseline still went through RaftCore; the benchmark's
`enable_local_lease_read` local-cache path is newer. Stable 0.10 provides that API, and the
`local_lease` experiment below measured 11-36% higher linearizable-read throughput with
~40% lower 64-reader p50/p99. The original lease gain is still material: **2.17x** for one
linearizable reader, **1.71x** at 64 readers, with p50/p99 reduced by 2-3x. Local-lease reads are
now the default; set `--read-policy read_index` to force a fresh quorum round. The contract and
fallback are documented in `docs/API.md`.

### Local lease-read experiment (2026-11-10)

Stable OpenRaft 0.10 adds `Config::enable_local_lease_read` and
`Raft::get_local_read_linearizer`. With the config enabled, a valid caller-side lease snapshot
authorizes the read without entering RaftCore's API queue; a cache miss or stale lease falls back
to the core lease path. `--read-policy local_lease` is now the default; the core `lease` mode
remains available for comparison.

`cargo bench --bench read_e2e -- --policy lease|local_lease` on the same four-node no-fsync
cluster (2,000 reads/reader, 100 warm-up, depth-20 key, events page 100), two runs per policy:

| Read-only case | Core `lease` | `local_lease` | Change |
|---|---:|---:|---:|
| `/linearizable_read`, 1 reader | 17.5-20.1k reads/s | 21.1-27.4k | +20-36% |
| `/linearizable_read`, 1 reader p50 / p99 | 47.8-55.8 / 72.7-74.8 µs | 34.8-47.3 / 61.5-65.9 µs | p50 down 15-38% |
| `/linearizable_read`, 64 readers | 49.4-51.1k reads/s | 56.6-56.9k | +11-15% |
| `/linearizable_read`, 64 readers p50 / p99 | 88.4-92.1 µs / 1.17-1.19 ms | 53.5-53.8 µs / 0.64-0.69 ms | p50 ~40%, p99 ~42-45% lower |
| `/events`, 1 reader | 7.3-7.4k reads/s, p50 134-138 µs | 8.1-8.2k, p50 119-120 µs | +11%, p50 down ~13% |
| `/events`, 64 readers | 38.9-40.8k reads/s | 44.0-45.2k | +8-16% |
| `/events`, 64 readers p99 | 3.67-3.73 ms | 3.21-3.39 ms | down 8-14% |

The mixed read/write rows point the same way: linearizable reads at 64 readers measured
41.3-42.6k/s local vs 33.2-33.6k/s core, and `/events` at 64 readers 39.3-40.3k vs 35.0-37.6k.
Local `/read` is not routed through the policy and stayed in its normal range, as expected.

Write-side cost was within noise. A single-node 64-client sustained `/write` run measured
87.5/87.7k writes/s on core lease vs 86.3/87.6k on local lease (p50 ~709/710 µs; process CPU
7.30 vs 7.27-7.33 cores). A 4-node 256-preconnected-client burst measured 77.5/82.7k core vs
84.6/81.3k local, also within the host's round-to-round spread.

Caveats: the cache rebuilds the leader snapshot after notifications/command batches, so a
read-heavy leader may pay CPU that these mixed rows do not isolate; a local lease hit can overtake
an unfinished write, so clients must await the write response before a read that must observe it.
Client retries are at-least-once and should carry `client_order_id` for replicated dedupe;
downstream event consumers should resume from `(log_index, ordinal)` and dedupe on `event_id`.
The same bounded-clock-drift contract applies. The local path is now the default; the core
`lease` mode remains available for comparison and for deployments that prefer the core queue order.

### Follower-read linearizer hop (2026-11-11)

`POST /follower_read` still contacts the leader for a fresh linearizer on every read. A follower-side
TTL cache was **not** adopted: a linearizer obtained before a write could be reused after the write
completed, so the follower could return state older than a completed write. The lease bounds leader
liveness, not commit freshness. The safe optimization is the leader-side lease path already used by
`/get_linearizer`, plus one shared follower-to-leader HTTP client (`tokio::sync::OnceCell`) instead
of building a client per read.

`cargo bench --bench read_e2e -- --policy read_index|local_lease` now includes `follower_read` on a
non-leader (200 reads/reader to bound the per-read HTTP-hop run time). Read-only and 64-reader mixed
rows:

| Policy | 1 reader | 1-reader p50 / p99 | 64 readers | 64-reader p50 / p99 | 64 mixed |
|---|---:|---:|---:|---:|---:|
| `read_index` | 6,419 reads/s | 152.1 / 259.2 µs | 24,351 | 482.3 µs / 4.95 ms | 5,856 reads/s |
| `local_lease` | 12,564 | 78.4 / 96.6 µs | 39,473 | 198.1 µs / 2.84 ms | 22,365 |

The local-lease default roughly doubles the one-reader follower throughput and improves 64-reader
p50/p99 by about 60%, because the leader avoids a fresh quorum round inside the hop. The remaining
cost is the HTTP request itself; caching the linearizer would remove it but weaken the read
guarantee, so it stays per-read. Follower `/read` is still the local, possibly stale option.

### Leader read offload: BFF state reads and event streaming (2026-12-02)

The order-system BFF polls `GET /demo/api/state` every second. Each poll reads `symbol_config`,
`orderbook_orders`, `orderbook_stops`, `orderbook_sequence`, `orderbook_spread` and
`orderbook_last_trade_price` through the leader-aware gRPC client; `read()` uses the currently
discovered leader. `orderbook_orders` is every resting order, and on the eurusd book the JSON is
about 4.8 MB. The gRPC `Read` handler serializes that state while holding the state-machine lock,
so a large read competes with apply on the leader. This is the main read-side risk, not just CPU.

The same leader is the only node that serves `EventService.StreamEvents`: the service obtains a
leader linearizer, then streams pages, and the ledger ingestor holds that long-lived stream.
Followers already support `POST /follower_read` (leader linearizer plus local state), and local
`POST /read` is explicitly stale-tolerant.

| Query | Current serving node | Offload |
|---|---|---|
| `POST /read` | Any node (local, possibly stale) | Point probes/diagnostics at followers |
| `POST /follower_read` | Follower data + leader linearizer | Already offloaded; one HTTP hop per read |
| `POST /linearizable_read`, `POST /events` | Leader linearizer + local data | Leader anchor only; the data can move |
| `EventService.StreamEvents` | Leader | Needs a follower anchor path |
| BFF `Read` (`symbol_config`, `orderbook_*`) | Leader | Periodic polls on a follower; post-write reads on the leader |
| `/events/status`, `/health`, `/metrics` | Any node (local) | Point monitoring at followers |
| Market-data publication | Leader-gated | Not a query; needs per-stream leaders/dedicated feed |

Recommended split:

1. Give `EngineGrpcClient` a read member (a non-leader from `members()`) for the 1 s state/book
   polls. Keep writes, the immediate post-write refresh and `events` on the leader, or pass the
   write's `log_index` as a `min_log_index` and have the follower wait for `last_applied` before
   answering. A short leader pin (for example 250 ms) after a write is the cheap version.
2. Add a gRPC follower-linearizable read (`ReadLinearizable`/`FollowerRead`) that mirrors
   `/follower_read`: fetch the leader linearizer, `await_ready` on the follower, then read the
   local state machine. The leader pays only the small linearizer request. Do not cache the
   linearizer across writes; the freshness rule from the 2026-11-11 follower-read note applies.
3. Extend `StreamEvents` to followers: the follower fetches the leader linearizer for the stream
   anchor, waits, then serves pages from its local event window. Point the ledger ingestor at a
   follower. The leader keeps the anchor, not the long-lived page encoding.
4. Keep writes/apply, Raft replication, the leader lease/ReadIndex anchor, membership,
   snapshot/purge and the market-data leader gate on the leader.

Constraints and risks:

- Follower lag: a local read may be older than the leader's commit. The 1 s desk poll tolerates
  that; read-after-write does not. Use the leader or a `min_log_index` wait for the refresh after a
  write.
- The follower's state-machine lock is held while the large view is cloned, but JSON serialization
  now runs after the guard is released. A hot follower can still lag while cloning
  `orderbook_orders`; spread reads across members or compact the view if that becomes the limit.
- `local_lease` assumes bounded clock drift; `ReadIndex` remains the fallback. A follower read that
  uses the leader linearizer inherits that contract.
- The leader still coordinates `ReadIndex`/lease; the offload removes data serving, not the anchor.

Measurement plan: compare leader and follower CPU, apply p99, `data_metrics`, `transport_metrics`
and `/read-policy/status` before and after; run `cargo bench --bench read_e2e -- --policy ...` and
a BFF state-poll load. If apply/WAL/replication dominates, follower reads will not move the needle;
measure the market-data publication path separately.

Implementation status: the gRPC API now has `ReadLinearizable` and leader-anchored
`GetLinearizer`; `StreamEvents` serves from a follower after the same anchor; `Read` accepts
`min_applied_index` and serializes outside the state-machine lock; and the order BFF prefers a
non-leader `engineMembers` address for periodic state/book polls, passing the last successful write's
log index as the barrier and falling back to the leader. The ledger client mirrors the policy with
`LedgerReadMode::PreferFollower` and a `min_seq` watermark: the BFF wallet poll can be served by a
voter, while order-status and cancel/amend sequence resolution stay leader-pinned. The 1 s desk
state poll now uses the bounded per-user pages from #43b instead of cloning the full book; the
remaining work is a dedicated state-poll load measurement (leader/follower CPU and apply p99) and
any tuning it justifies.

### OpenRaft minimal benchmark comparison (2026-11-08)

The upstream [`openraft/benchmarks/minimal`](https://github.com/databendlabs/openraft/tree/main/benchmarks/minimal)
harness isolates OpenRaft: three nodes in one process, an in-memory log store and empty state
machine, a function-call network and empty requests. It is an overhead floor, not a capacity
number for this engine. The upstream README reports M1 Max/M3 Max numbers; ours are M4, so compare
directions rather than exact ratios.

| Upstream measurement | Result |
|---|---:|
| 1 client, single writes | 33,000 put/s |
| 64 clients | 912,000 put/s |
| 256 clients | 1,808,000 put/s |
| 1,024 clients | 3,006,000 put/s |
| 4,096 clients | 3,548,000 put/s |
| 4,096 clients, batch 4 | 5,615,000 put/s |
| Lease read, 1 reader | 100,805 → 9,110,300 reads/s (90.4x) |
| Lease read, 64 readers | 2,347,080 → 9,139,761 reads/s (3.9x) |

The one-client result is about 30µs per write; our 4-node no-fsync cluster measures 186.75µs p50
(5,039 writes/s), and the single-node no-fsync control 87.46µs (10,165 writes/s). The upstream
harness has no HTTP JSON, WAL, order book, event construction or real gRPC, so the gap is the
application path, not Raft itself. The 3.5M/s and 5.6M/s figures are not capacity targets.

What transfers:

- **Lease reads are the largest read-side lever.** Our `/linearizable_read` and `/events` use
  the configured read policy (`src/network/api.rs`); the gRPC `StreamEvents` stream anchors once
  per stream (`src/network/grpc/events.rs`), and follower reads fetch a leader linearizer through
  `src/network/management.rs`. A follower stream or gRPC `ReadLinearizable` pays one anchor hop on
  the leader and then serves pages/values locally through `src/network/grpc/linearizer.rs`. Lease reads (the caller-side local cache by default) avoid the
  heartbeat round while the lease is valid; a stale lease falls back to `ReadIndex`, which pays the
  quorum round trip.
  The upstream benchmark reports 90.4x/3.9x for its local lease path. OpenRaft 0.10 has
  `enable_local_lease_read`/`get_local_read_linearizer`, and the default
  `local_lease` mode measured 11-36% higher linearizable-read throughput with ~40% lower 64-reader
  p50/p99; the core `lease` path remains available. Use `--read-policy read_index` when clock
  drift is not bounded.
- **Batch and concurrency tuning still has headroom.** Our `/write_batch` 128-order path reaches
  227,319 orders/s versus 5,039 sequential writes/s, so application batching is already the main
  throughput lever. For independent clients, sweep client count and the server-side batch knobs:
  the upstream benchmark sets `max_payload_entries = 1,024` and `purge_batch_size = 1,024`; our
  defaults are 300 and 1, with `api_batch_linger_ms = 0`. The 2026-11-08 sweep tested those knobs
  and found no setting beat the defaults; the later pre-connected sweep put the write plateau at
  512-1,024 in flight, not 256. See the write-control section above.
- **Separate client and server runtimes.** The upstream harness runs clients on one runtime and
  servers on 16 workers. Our `cluster_e2e` currently runs the load generator and all four nodes on
  one runtime, so the published 5,039/35,152 numbers include driver contention. A separate client
  runtime or process is the next measurement fix; a four-process/four-host run is the deployment
  check.
- **Asynchronous append is the storage-side analogue.** The upstream `LogStore::append` inserts
  into memory, returns, and signals `IOFlushed` after a delayed flush; its test asserts entries are
  readable before the flush completes. The async-WAL prototype now implements the same contract
  behind the `async-wal` feature: a pending-entry cache, a background fsync, `IOFlushed` only
  when durable, and crash tests. It improved storage throughput 6.6x but did not improve Raft
  request throughput, so it remains off by default.
- **Instrumentation and build settings.** The upstream harness uses `runtime-stats`, flamegraph,
  tokio-console and a profile binary that measures startup memory, write allocations, latency and
  snapshot cost; it also builds with thin LTO and `codegen-units = 1`. The local thin-LTO A/B was
  within host spread and did not beat the default profile. `/metrics` now exposes
  `data_metrics`, `server_metrics` and (with `--features profiling`) the compact `runtime_stats`
  histograms; `cluster_e2e --help` documents the flamegraph and tokio-console setup. The
  remaining step is to record the before/after benchmark rows with those histograms enabled
  (`TODO.md` §16).
- **Follower-read cache is a later step.** The leader's lease read makes `/get_linearizer`
  cheaper, but a follower still pays one leader HTTP hop per read. A short-TTL linearizer cache
  bounded by the leader lease could remove it; it needs a safety analysis and is not a first move.

Do not copy the upstream in-memory store, function-call network, disabled heartbeats/elections,
200ms election timeout or empty-request capacity numbers into production. The harness is for
attribution, not deployment sizing.

### OpenRaft quick wins (2026-11-06)

The 2026-11-06 rerun includes the P1 OpenRaft utilization changes:
`replication_lag_threshold = 150_000`, `heartbeat_min_interval = 500 ms`,
server-side 1 MiB HTTP/2 stream / 4 MiB connection windows with 5 s / 3 s keepalive,
snapshot chunks from `RPCOption::snapshot_chunk_size()` (3 MiB default,
8 MiB cap), and `/ready` gated on `Raft::wait_for_recovery`. The client factory now
selects explicit replication (1 MiB / 4 MiB, 5 s / 3 s), heartbeat (256 KiB / 1 MiB,
5 s / 3 s) and snapshot (1 MiB / 4 MiB, 5 s connect, 10 s / 5 s keepalive) profiles.
The e2e and storage tables above are the post-change baseline. A dedicated
heartbeat-stream-count and snapshot-transfer-time measurement is still a P2
follow-up (`TODO.md` §16).

### Runtime flavor A/B (2026-10-31)

The node binary now uses a multi-threaded Tokio runtime; the previous
`#[actix_web::main]` setup used actix-rt's current-thread runtime. To measure the
runtime flavor alone, `cargo bench --bench e2e` was run with `-- current` and with
the default multi-thread mode in alternating fresh processes (four runs each, medians). The HTTP
workers are separate threads in both cases; only the runtime hosting RaftCore,
apply, gRPC, the snapshot timer and the feed changes.

| Workload | Current-thread | Multi-thread | Delta |
|---|---:|---:|---:|
| Sequential `/write` | 257 writes/s | 254 writes/s | ~0% |
| Concurrent `/write` (1,000 in flight) | 16,783 writes/s | 16,688 writes/s | ~0% |
| `/write_batch`, 8 orders | 1,912 orders/s | 1,940 orders/s | +1.5% |
| `/write_batch`, 32 orders | 7,622 orders/s | 7,450 orders/s | -2.3% |
| `/write_batch`, 64 orders | 14,426 orders/s | 14,443 orders/s | ~0% |
| `/write_batch`, 128 orders | 27,632 orders/s | 27,324 orders/s | -1.1% |
| Concurrent batches (100 x 32) | 147,356 orders/s | 152,368 orders/s | +3.4% (high variance) |

The current-thread case uses a plain current-thread Tokio runtime; actix-rt's
system runtime has the same scheduler shape. The benchmark driver shares the
runtime with the node, so tail numbers include driver scheduling as well as the
server.

The medians are within run-to-run noise. These workloads are dominated by WAL
`sync_data` and the serialized state-machine apply path, not by background-task
scheduling, so the runtime switch alone does not improve them. It remains the
enabler for isolating gRPC, snapshot and feed work; the next gains require the
snapshot, lock-scope and sink/read offloads below.

### Pinned-core pass (2026-11-04)

The pinned-core pass reduces scheduler noise by pinning the benchmark to one core. The e2e bench now accepts `--pin <cpu>`: on Linux it calls `sched_setaffinity` before the
runtimes start, so threads created afterwards inherit the mask (equivalent to
`taskset -c <cpu> cargo bench --bench e2e`). On macOS and the BSDs it fails loudly, because those
hosts expose no process core-pinning API.

This host is macOS, so the recorded pass uses the closest available approximation,
`cargo bench --bench e2e -- current`: one Tokio worker hosts RaftCore, apply, gRPC and the snapshot
timer, while Actix keeps its separate HTTP worker threads.

| Workload | Multi-thread (unpinned) | Current-thread (approximation) |
|---|---:|---:|
| Sequential `/write` | 256 writes/s | 258 writes/s |
| Sequential `/write` p50 / p99 | 3.93 ms / 5.10 ms | 3.95 ms / 5.22 ms |
| Concurrent `/write` (1,000 in flight) | 19,651 writes/s | 18,186 writes/s |
| Concurrent batches (100 x 32) | 156,034 orders/s | 140,068 orders/s |

The two runs are within the 5-10% run-to-run noise, so removing Tokio's multi-thread scheduler did
not move the tail: p99 stays ~1.3x p50 and the p50 stays at the WAL `sync_data` cost. A true
pinned single-core run remained a Linux-only measurement until the 2026-11-11 container run below.

### Linux container pinned pass (2026-11-11)

The four-container OrbStack lab (`scripts/orbstack-cluster.sh`) makes the pinned pass available
without a second machine. The containers share OrbStack's Linux 7.2.12 aarch64 kernel; the
measurement runs in a `matchengine-raft:builder` container pinned to CPU 0 on an M4 MacBook Air
(10 vCPU, 12 GiB OrbStack VM). The full Linux `cargo test` (220 lib + 3 bridge + 74 cluster), the
async-WAL cluster tests, `apply_path --check` and both pinned e2e modes passed.

| Pinned e2e mode | Sequential writes/s | p50 | p99 | Concurrent writes/s | Concurrent batches (orders/s) |
|---|---:|---:|---:|---:|---:|
| WAL fsync disabled | 24,161-24,818 | 39-40.6 µs | 50.4-53.4 µs | 3,401-3,471 | 3,572-4,370 |
| Every append fsync | 1,042-1,330 | 579-655 µs | 3.51-4.10 ms | 3,470-3,752 | 3,923-4,076 |

The split is the expected one: with fsync disabled the p99 is ~50 µs, while every-append fsync
pushes p50 to ~0.6 ms and p99 to ~3.5-4.1 ms. Pinning removes the scheduler contribution but not
the WAL sync cost. The container's fsync is faster than the 2026-11-04 macOS approximation
(258 writes/s, p50 3.95 ms, p99 5.22 ms) because the WAL lives on the OrbStack Linux filesystem,
not APFS; this is a Linux-kernel check, not a bare-metal disk baseline.

The Linux `apply_path --check` initially failed the blank row with 3 calls / 4,143 bytes: a
one-time runtime/lock initialization attributed to the first entry after the counter reset.
`match_engine/benches/apply_path.rs` now warms up 64 blank entries before reset; blank is 0 calls on Linux and
the other rows match the macOS ceilings (rest 3.17, cancel 3.00, fill 4.00, batch blank 1.02,
batch rest 3.19 allocs/entry).

### P0 optimization A/B (2026-10-31)

`cargo bench --bench p0_bench -- duplicate|read|read-page|snapshot` compares the P0
state-machine changes with the last pre-P0 commit. Both runs use the same
multi-threaded benchmark runtime, so the runtime flavor is not a variable.

| Workload | Before P0 | After P0 | Change |
|---|---:|---:|---:|
| Duplicate retry, 262k-event window, mean | 781 µs | 0.32 µs | ~2,400x faster |
| Duplicate retry, p99 | 1.10 ms | 0.42 µs | ~2,600x faster |
| Large read under writes, write p99 | 12.0 ms | 9.5 ms | -21% |
| Large read under writes, write max | 1.12 s | 20 ms | -98% |
| Large `orderbook_orders` read p99 | 174 ms | 134 ms | -23% |
| Snapshot build+write, 100k orders | 13.9 s | 15.5 s | no gain in this setup |
| Writes during snapshot, p99 | 8.6 ms | 9.1 ms | no gain in this setup |

The duplicate-retry result is the direct effect of replacing the linear event
window scan with a `(log_index, ordinal)` binary search. The large-read case
shows the lock release: the old path serialized the whole book while holding the
state-machine lock, producing the 1.1 s write outlier; the new path clones the
orders under the lock and serializes after releasing it.

The snapshot phase did not improve because its cost is dominated by the
snapshot encode plus fsync, and the multi-threaded runtime already has spare
workers for the writers. The offload still keeps encode/decode off the runtime
worker, but the total snapshot duration is unchanged; snapshot byte sharing and
the `to_content` deep copy remain the P2 opportunities.

## Market-data feed load

Real tokio tap, bounded queue and processor; null sink, so this measures the
feed pipeline without JSONL or network I/O. Each frame carries **10 fills**.

| Target | Offered | Processed | Dropped frames | GAPs | Peak queue | Publish / drain |
|---|---:|---:|---:|---:|---:|---:|
| 50k fills/s, queue 8,192 | 49,480 fills/s | 49,480 fills/s | 0 | 0 | 67 / 8,192 | 1.002 s / 208 ns |
| 500k fills/s, queue 8,192 | 495,072 fills/s | 495,072 fills/s | 0 | 0 | 169 / 8,192 | 1.002 s / 250 ns |
| 2M fills/s overload, queue 128 | 1,978,685 fills/s | 1,876,238 fills/s | 10,261 | 7,956 | 129 / 128 | 1.002 s / 292 ns |

At 500k fills/s the 8,192-frame queue stays far below capacity and the processor
keeps up. The deliberate 2M fills/s overload shows the bounded-queue contract:
frames are dropped rather than blocking `apply`, and the processor emits `GAP`
markers. Peak queue includes one frame handed to the processor but not yet
ingested, so it can show `capacity + 1`.

The idle heartbeat adds at most one diagnostic `STATUS` per second when no entry
is applied (`--market-data-aeron-heartbeat-ms`, default 1000; `0` disables). It
runs on the off-thread processor and does not touch `apply`.

## WebSocket fan-out (2026-11-10)

`cargo bench --manifest-path market_data_system/Cargo.toml --bench ws_fanout --
--clients N --updates M --rate R` starts the reference service on a channel source,
connects N loopback WebSocket clients to `@bookTicker`, and publishes M BBO updates at R/s.
The hub serializes each payload once and fans the same `Bytes` out to every connection.

| Clients | Updates | Offered | Delivered frames | Per client | Aggregate |
|---:|---:|---:|---:|---:|---:|
| 16 | 2,000 | 19,790/s | 15,973 | 998.3 | 158,052 frames/s |
| 64 | 5,000 | 4,996/s | 110,649 | 1,728.9 | 110,571 frames/s |
| 64 | 5,000 | 19,997/s | 46,560 | 727.5 | 186,217 frames/s |

`@bookTicker` is a latest-value stream, so a slow connection intentionally drops older
updates in its forward task; delivered frames are the effective fan-out, not a promise that
every offered update reaches every client. The service remains bounded by the per-connection
queue and closes a consumer with `1013` when it falls too far behind. These are local
macOS/loopback numbers and exclude Aeron ingestion and JSON encoding changes under load.

### Fan-out and slow-consumer soak (2026-11-25)

`scripts/market-data-soak.sh` (design in
[`docs/MARKET_DATA_SOAK_DESIGN.md`](./MARKET_DATA_SOAK_DESIGN.md)) drove the deployed
`global-marketdata` service through `ws://terminal.match-eu-1.example/md/ws` with **32 clients ×
16 streams** (bookTicker, trade, depth@100ms and kline_1s across 8 symbols), 15 s per phase, while
the continuous replay kept writing orders. The instrumented service images were
`aeron-arm64-v10` / `history-arm64-v7`.

| Phase | Frames | Depth gaps | Reconnects | Driver errors |
|---|---:|---:|---:|---:|
| baseline (0 clients) | 0 | 0 | 0 | 0 |
| steady | 20,169 | 0 | 0 | 0 |
| churn (SUBSCRIBE/UNSUBSCRIBE) | 20,030 | 0 | 0 | 0 |
| snapshot storm | 21,224 | 0 | 0 | 0 |
| slow consumers (25%) | 20,864 | 0 | 0 | 0 |
| reconnect burst (100%) | 36,702 | 0 | 32 | 0 |

Service counters after the reconnect phase: `queue_peak` **444** (per-connection cap 1,024),
`broadcast_lag` **0**, `close_code_1013` **0**, `frames_encoded` **82,876** with **2.62 ms** total
framing CPU (0.032 µs/frame), `terminal_conflated` **16,528**. Eight engine node snapshots sampled
once per second showed `market_data.dropped_frames = 0`, `gaps = 0` and `queued_peak = 0` while
`raft.last_applied` advanced from ~747,000 to ~747,660 under the replay load; no engine pod
restarted and both observability checks (before/after) passed. Raw JSONL samples and the generated
report are under `dist/soak/lab-soak-pass/` (gitignored). These are single-node OrbStack results:
they prove bounded per-instance fan-out and engine isolation, not multi-host fabric behaviour.

### WebSocket aggregate tier and frame byte budget (#18b, 2026-12-09)

Local `ws_soak` runs on the Apple-silicon development host (same-host loopback, client and service
in one process), with the terminal profile, 100 ms conflation, 2,000 frames/s budget, queue 1,024,
`max_queue_bytes=1 MiB`, `max_total_queue_bytes=256 MiB`, and the source emitting BBO only. The
first two rows use 3 symbols and four stream keys per connection; the 16 × 1,024 row uses 256
symbols so every connection can hold 1,024 unique `(symbol, stream)` keys.

| Run | Connections | Subscriptions | Frames | Errors | Queue peak (process) | Duration | CPU |
|---|---:|---:|---:|---:|---:|---:|---:|
| 4,096 × 1 BBO | 4,096 | 4,096 | 404,909 | 0 | 526,040 B | 10 s | not sampled |
| 4,096 × 4 mixed | 4,096 | **16,384** | 1,141,186 | 0 | **1,593,128 B** | 10.85 s | 70.73 CPU-s (~6.5 cores) |
| 16 × 1,024 mixed | 16 | **16,384** | 87,665 | 0 | **425,184 B** | 10.60 s | 17.49 CPU-s (~1.6 cores) |

Command shape:

```sh
BIN=market_data_system/target/release/deps/ws_soak-*
$BIN --mode local --phase steady --clients 4096 --streams 4 --duration 10 --rate 2000 \
  --connect-delay-ms 2 --connect-retries 5 --max-connections 4096 --max-subscriptions 16384 \
  --label b2-4096x4 --out /tmp/ws-soak-b2.jsonl
```

All three runs report `connection_rejections=0`, `subscription_rejections=0`,
`close_code_1013=0`, `broadcast_lag=0` and zero client errors. The 4,096 × 4 row is the process
aggregate tier: **16,384 live receivers**, exactly the configured `max_subscriptions`. The
**4,096 × 1,024 = 4,194,304** product is intentionally not admitted; the receiver budget is
16,384. Fast reduced-limit tests cover the connection and per-connection rejection path, and the
large-frame test measures the byte budget:

| Payload | Frame bytes |
|---|---:|
| 200-level depth snapshot | **12,278** |
| Combined `/stream?streams=…` depth envelope | **12,317** |
| Test queue peak (`max_queue_bytes=64 KiB`) | 12,317 |

At the production 1 MiB per-connection cap, the 12.3 KB depth frame exhausts the **byte** budget
after roughly 85 queued frames, before the 1,024-frame count cap; the 256 MiB process cap is the
aggregate backstop. At 4,096 connections the average process allowance is 64 KiB per connection,
so large/combined frames bind the byte budget first. These are same-host synthetic BBO/loopback
measurements, not real-network latency or production TLS; the following #18c section adds real
NATS/Aeron ingestion under load. The large-frame
aggregate and slow-consumer `1013` rows were completed by #18a on 2026-12-15 (below); the B9 RSS/FD
progressive curve remains optional capacity profiling.

### Local soak and #18b large-frame/slow-consumer follow-ups (#18a, 2026-12-15)

`ws_soak` local mode was fixed and extended so it can serve as a long-running soak gate without the
old source-lifetime failure. The local channel source now seeds a valid depth snapshot and emits
every subscribed stream type — `bookTicker`, `trade`, `depth@100ms` and `kline_1s` — instead of
BBO only. `--payload` selects `mixed` (default), `bookTicker`, `trade`, `kline`, `depth-update`,
`depth-snapshot` (large RESET snapshots) or `combined` (`/stream?streams=...` envelope);
`--snapshot-levels` sets the synthetic depth size (200 for the large-frame rows below). The
producer runs until shutdown, client loops use a periodic read wake-up (`--read-deadline-ms`,
default 1000) so quiet streams and stop signals cannot strand the run, slow-consumer injection
happens only in the `slow` phase, and clients count `1013` closes correctly and reconnect after a
`1013` to receive a fresh cached snapshot. `scripts/market-data-soak.sh` exposes the same switches
through `PAYLOAD`, `SNAPSHOT_LEVELS`, `SLOW_FRACTION`, `SLOW_PAUSE_MS`, `MAX_QUEUE_BYTES`,
`MAX_TOTAL_QUEUE_BYTES`, `SYMBOLS` and `EXPECT_SLOW_1013`.

Local runs on the Apple-silicon development host (same-host loopback, client and service in one
process; `snapshot_levels=200`, terminal profile, queue 1,024, 1 MiB per connection and 256 MiB
process byte caps unless noted):

| Run | Shape | Duration / rate | Frames | Max frame | Queue peak (frames / bytes) | Closes 1013 | Errors / gaps / source losses | Peak RSS | Wall |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Mixed 5-phase soak | 64 clients × 16 streams (4 symbols, all four kinds) | 5 s × 5 phases, 2,000/s | 344,209 steady / 331,066 churn / 346,376 storm / 317,926 slow / 359,131 reconnect | 12,290 B | 18 / 243,433 B (steady) | 16 in slow phase (all injected slow clients) | 0 / 0 / 0 | not sampled | 5 s per phase |
| B2 mixed aggregate | 4,096 × 4 mixed (4 symbols) | 5 s, 200/s | **702,258** (bookTicker 147,594; trade 201,277; depth-update 163,081; kline 182,114; snapshots 4,096) | 12,289 B | 14 / 356,294 B | 0 | 0 / 0 / 0 | **764.4 MiB** | 5.85 s |
| B7 depth aggregate | 4,096 × 4 `depth@100ms` | 5 s, 2 snapshots/s | 99,646 (55,502 depth snapshots, 39,261 resync, 4,096 control) | **12,289 B** | 3 / 1,061,229 B | 0 | 0 / 0 / 0 | **968.8 MiB** | 6.90 s |
| B7 combined aggregate | 4,096 × 4 combined `/stream` | 5 s, 2 snapshots/s | 99,153 (55,646 depth snapshots, 39,411 resync, 4,096 control) | **12,329 B** | 3 / 3,117,242 B | 0 | 0 / 0 / 0 | **921.2 MiB** | 6.87 s |
| B8 slow depth consumers | 32 × 4 `depth@100ms`, 25% slow for 1.5 s, `max_queue_bytes=64 KiB` | 6 s, 300/s | 109,067 (54,591 snapshots, 54,436 resync) | 12,291 B | 10 / 604,414 B | **8** (all slow clients; each reconnected for resync) | 0 / 0 / 0 | 35.1 MiB | 6.03 s |

For the mixed 5-phase row, all four stream kinds were delivered in every phase (`frame_kinds` in
the artifacts), reconnect completed 64 reconnects in the reconnect phase, and `source_losses`,
`decode_errors`, `feed_identity_rejections` and `feed_stream_mismatches` stayed 0. In B2 all
16,384 subscriptions were admitted with zero connection/subscription rejections. In B7 both
4,096 × 4 large-frame shapes kept all 16,384 subscriptions, stayed within the byte cap, and
produced zero `1013` closes, client errors or sequence gaps. In B8 the eight slow clients were the
only ones closed with `1013`; all eight reconnected and received a snapshot, while the healthy
24 clients stayed contiguous with zero errors. `queue_bytes_peak` is the process-wide aggregate
across connections; `queue_peak` is the highest used outbound slot count on a connection.

Reproduction (the release bench was built with
`cargo bench --manifest-path market_data_system/Cargo.toml --bench ws_soak --no-run`):

```sh
BIN=$(ls market_data_system/target/release/deps/ws_soak-* | grep -v '\.d$' | head -1)
SYMS='eurusd:1:EUR:USD,gbpusd:2:GBP:USD,btcusdt:3:BTC:USDT,ethusdt:4:ETH:USDT'

# Mixed local soak across all phases (also runs through scripts/market-data-soak.sh).
"$BIN" --mode local --phase steady --payload mixed --clients 4096 --streams 4 \
  --symbols "$SYMS" --duration 5 --rate 200 --snapshot-levels 200 \
  --connect-delay-ms 1 --connect-retries 8 --label b2-mixed-4096x4 \
  --out /tmp/ws-soak-b2.jsonl

# B7 large-frame aggregate: raw depth snapshots and combined envelope.
"$BIN" --mode local --phase steady --payload depth-snapshot --clients 4096 --streams 4 \
  --symbols "$SYMS" --duration 5 --rate 2 --snapshot-levels 200 \
  --connect-delay-ms 1 --connect-retries 8 --label b7-depth-4096x4 \
  --out /tmp/ws-soak-b7-depth.jsonl
"$BIN" --mode local --phase steady --payload combined --clients 4096 --streams 4 \
  --symbols "$SYMS" --duration 5 --rate 2 --snapshot-levels 200 \
  --connect-delay-ms 1 --connect-retries 8 --label b7-combined-4096x4 \
  --out /tmp/ws-soak-b7-combined.jsonl

# B8 slow-consumer isolation with 64 KiB per-connection byte cap.
"$BIN" --mode local --phase slow --payload depth-snapshot --clients 32 --streams 4 \
  --symbols "$SYMS" --duration 6 --rate 300 --snapshot-levels 200 \
  --max-queue-bytes 65536 --slow-fraction 0.25 --slow-pause-ms 1500 \
  --label local-18a-slow --out /tmp/ws-soak-b8.jsonl
```

Raw JSONL samples and generated reports are under the gitignored `dist/soak/local-18a-mixed/`,
`dist/soak/local-18a-b7/` and `dist/soak/local-18a-slow/` directories. These are single-host,
in-process synthetic results (same caveats as the #18b table); they close the #18a local-soak and
B7/B8 follow-ups but are not a production or multi-host capacity claim. `ws_soak --mode remote`
still drives the deployed ingress with the same phases and now supports the payload/read-deadline
options.

### Real NATS/Aeron ingestion fan-out parity (#18c, 2026-12-22)

`market_data_system/tests/transport_fanout.rs` drives the same deterministic load through both
real transports into the service and eight subscribed WebSocket clients. Each cycle offers three
stream messages (`trade`, `bookTicker`, `kline_1s`) and then a 20-level reset depth snapshot
(~1.5 KiB, fragmented across Aeron frames); the service is configured in exact mode (terminal
conflation and frame budget disabled) so the expected fan-out shape is exact. The test waits for
the three stream outputs to drain before offering snapshots, avoiding dependence on cross-stream
polling order. Each of the eight clients must receive all 1,280 per-client frames for a 256-cycle
run (256 each of `trade`, `bookTicker`, `kline`, `resync` and `depthSnapshot`), with identical
payload bytes across clients and transports and zero decode/source-loss/gap/broadcast-lag/1013
counters. `NATS_URL` selects a real NATS server; without it the test uses an in-process Core
protocol broker so CI stays self-contained.

Evidence run on the development host (debug test build, loopback, a real `nats:2.11-alpine`
server at `nats://127.0.0.1:14223`, and an embedded Aeron media driver):

| Run | Offered load | Fanout result | NATS / Aeron wall | Max frame |
|---|---|---:|---:|---:|
| Default parity | 8 clients × 256 cycles (1,024 wire frames) | 10,240 frames, 421,158 B/client, exact payload parity | 543 ms / 1,574 ms | 1,237 B |
| Scaled parity | 8 clients × 2,048 cycles (8,192 wire frames) | 81,920 frames, 3,387,836 B/client, exact payload parity | 4,058 ms / 4,262 ms | 1,238 B |

Both runs had zero client errors, sequence gaps, decode errors, source losses, broadcast lag,
terminal conflation/throttling and `1013` closes. The scaled run delivered 27.1 MB of aggregate
WebSocket payload across 81,920 frames. These are single-host debug-test measurements including
connection setup and in-process clients; they are transport-admission evidence, not production
latency or multi-host capacity numbers.

The parity test exposed a real Aeron source bug: a 20-level snapshot exceeded Aeron's default MTU
and `AeronSubscription::poll_fn` delivered raw fragments, so `wire::decode` failed on every
fragmented snapshot. `AeronSource` now wraps each stream subscription in an
`AeronFragmentAssembler` before decoding, and `tests/aeron.rs` adds
`fragmented_aeron_snapshot_is_reassembled_before_decode` plus the single-node multi-subscriber
load test. Reproduce with:

```sh
NATS_URL=nats://127.0.0.1:14223 TRANSPORT_FANOUT_CLIENTS=8 TRANSPORT_FANOUT_CYCLES=2048 \
  cargo test --manifest-path market_data_system/Cargo.toml \
    --features aeron,aeron-precompiled --test transport_fanout --locked -- --nocapture
```

### Terminal private-push payloads (2026-12-14)

The quickstart desk measured on a 146-contract options chain:

| Surface | Bytes | Cadence |
|---|---:|---|
| `GET /demo/api/state?target=gbpusd&user_id=1` with the catalog | 102,749 | 1/s (old terminal) |
| the same response with `include_backends=false` | 7,547–8,356 | 1/s (new terminal) |
| `GET /demo/api/backends` (legacy catalog) | 95,202 | not read by the React terminal |
| `GET /api/v3/exchangeInfo` (spot) | 1,035 | once + 60 s refresh |
| `GET /fapi/v1/exchangeInfo` (perp) | 939 | once + 60 s refresh |
| `GET /eapi/v1/exchangeInfo` (146 options) | 120,798 | once + 60 s refresh, shared contract cache |
| Options private `SNAPSHOT` (200-order history, before #59d) | 237,262 | connect/resync only; replaced by a 50-order recent window |
| Options private `OVERVIEW_PATCH` (placement) | 1,383 | per applied batch; changed account/order only |
| Options private `OVERVIEW_PATCH` (cancel) | 1,346 | per applied batch; order state/removal only |
| Options private `OVERVIEW_PATCH` regression ceiling | **4,096** | `overview_patch_stays_under_the_documented_ceiling` unit test |

Before this change the 1 Hz desk poll repeated the ~95 KB target catalog every second. The
terminal now discovers the three products from the Binance-shaped exchangeInfo documents and
sends `include_backends=false`, so a 146-contract chain costs a few KB per desk poll plus the
catalog once per minute. The private asset and match-event sockets also share one poll/watcher per
`(target,user)` and per target respectively; N idle tabs no longer mean N ledger reads or N engine
`/events` long-polls. Two desk sockets on one target both received the same 19-event page from one
watcher in the lab check. The options private stream sends one full `SNAPSHOT` on connect and
`OVERVIEW_PATCH` (changed sections only) afterwards: a placement was 1,383 bytes and a cancel was
1,346 bytes. The connect `SNAPSHOT` now carries at most **50** recent orders; older history is
loaded lazily from `GET /options/v1/orders` when the history tab opens. A unit test pins the
single-order `OVERVIEW_PATCH` ceiling at **4,096 bytes** so a regression that resends the whole
order window fails CI.

#59 also closed the remaining private-push scale gaps (2026-12-15):

- **Admission and overflow (#59a).** Desk `/demo/api/private/{assets,events,stream}` and the
  options `/private/stream` share one `PrivateSocketLimiter`: global default 8,192 connections per
  replica, per-user default 16 (`--private-ws-max-connections{,-per-user}`). A per-user cap answers
  `429` with `Retry-After: 1`; the global cap answers `503`; the RAII lease releases on socket exit.
  A slow consumer whose bounded queue fills receives an explicit close frame `1013` rather than
  accumulating queued frames.
- **Adaptive assets (#59b).** One `AssetHub` poll per `(target,user)` backs off from 1 s to 2 s,
  4 s and 5 s while unchanged, resets to 1 s on a changed frame, and wakes immediately when the
  shared match-event watcher observes events for that target. `/metrics` exposes
  `order_private_asset_accounts`, `_subscribers`, `_polls_total`, `_changed_total`,
  `_polls_per_second`, `_changed_frame_ratio`, plus event hub and socket/limit/rejection gauges.
- **Shared events and soak (#59c).** `/demo/api/private/events` and `/demo/api/private/stream` both
  use the shared per-target `EventHub`. A fresh subscriber starts at the retained tail without
  replaying history; burst pages advance by `next_after` (never the engine tail) and retention loss
  resyncs with reason `trimmed`. Unit tests fan one page to 1,000 sockets with one in-flight
  watcher, assert burst pages are not lost or duplicated with ring backfill on reconnect, and
  assert 1,000 asset sockets share one poll per account. The soak creates 1,000 sockets on one
  target/user in-process; the worker budget is bounded by distinct `(target,user)` and target
  watchers, not sockets.
- **Smaller options reads (#59e).** Normal options `dispatch_batch` updates use per-contract
  `GetUserState` (`user_state_after`) plus batched `GetOrders` (`orders_after`) for only the
  changed order ids and merge into the cached overview; `user_overview_after` remains the
  gap/reconnect fallback. The normal fill/order path no longer reads all contracts and up to 200
  orders and 64 transfers per affected user per batch.
- **Binance-shaped desk pushes (#59f).** The match-event watcher emits `executionReport` (spot) and
  `ORDER_TRADE_UPDATE` + `ACCOUNT_UPDATE` (perp) frames scoped to the subscribed user before the
  raw event page. Terminal `patchDeskStateOrder` updates/removes open orders from fills, cancels,
  amends and new rests, and `ACCOUNT_UPDATE` patches positions/account balance; the
  `/demo/api/state` fallback still runs for unpatched events, reconnect and the 30 s reconcile.
  Perp terminal orders remain resolvable for event projection through the retained router binding
  (`Read` key `binding:<target>:<sequence>`).

### Perp ledger read budget (2026-12-15, #46g)

`cargo bench --manifest-path perp_ledger/Cargo.toml --bench read_budget` measures the per-cell
admission path (`perp_ledger/src/read_budget.rs`) with the default 256 concurrent-request and
4,096 weighted-unit limits. On the development host, 200,000 acquisitions per round over five
rounds reported best-of: point permit **40.6 ns/op**, `GetUserState` permit (cost 9) **39.2 ns/op**,
and a rejected 4,096-row page (cost 65 against a 64-unit budget) **42.2 ns/op**. The one-second
rate window was disabled for the tight loop; its reset/reject path is covered by deterministic
unit tests. The overhead is two atomic reservations plus a permit drop per read, so the budget
does not add measurable cost beside the state lock. Bounded read pages remove O(cell) work:
`bindings_page` binary-seeks the retained binding log, a 520-crossed-conditional page stays at the
requested 10 rows, bridge complete/failed/all pages merge creation-ordered indexes, and console
order/position pages read derived `(created_seq, order_id)` / `(user, instrument)` indexes
(`cargo test --manifest-path perp_ledger/Cargo.toml`).

### Transport observability (2026-11-10)

`GET /metrics` now includes `transport_metrics` (also embedded in
`GET /console/api/node` as `transport`):

- `heartbeat_streams` / `heartbeat_requests` and `replication_streams` /
  `replication_requests` count the gRPC `AppendStream` sessions and requests opened by this process.
- `snapshot_sent` / `snapshot_received`, bytes, average and max microseconds count every completed
  snapshot send and receive/install.

Measured on the reference host:

| Scenario | Heartbeat streams / reqs | Replication streams / reqs | Snapshot |
|---|---:|---:|---:|
| 4-node startup + membership | 2 / 2 | 6 / 12 | — |
| 64-client sustained write sweep, `--snapshot-logs 200` | 0 / 0 | 8 / 640 | — |
| Snapshot install test (tiny 4,104-byte snapshot) | — | — | leader sent 2, avg 34.4 ms, max 39.9 ms; learner received 2, avg 33.7 ms, max 39.3 ms |

The zero heartbeat streams under sustained replication are the intended
suppression: `heartbeat_min_interval` avoids opening a heartbeat stream while a
replication response was just acknowledged. Startup/idle periods still show the
heartbeat streams. Counts are process-local and reset on restart; the snapshot
numbers use a deliberately tiny book and are a measurement sanity check, not a
capacity result.

## Storage benchmark

`cargo bench --bench storage` writes 20,000 real `MatchEngineRequest::place`
entries in batches of 100, with 512 KiB segments:

| Operation | Result |
|---|---:|
| Append 20k entries | 768.0 ms |
| Append throughput | 26,043 entries/s |
| Read 20k entries | 7.65 ms |
| Read throughput | 2,614,579 entries/s |
| Reopen/recover 20k entries | 6.78 ms |
| Recovered entries | 20,000 |

The 2026-11-08 rerun reports the median of five runs with fsync every append.
Append throughput is fsync-bound in that mode (one durable batch per 100 entries); read and
recovery benefit from sequential segment scanning and coalesced `pread` calls. The A/B below
covers no-fsync and periodic modes.

### WAL fsync A/B (2026-11-07)

WAL fsync is controlled by `RAFT_WAL_FSYNC_MS`:

- unset: no fsync (the default); a crash can lose acknowledged writes.
- `0`: fsync every append batch.
- `N > 0`: a Tokio `wal-fsync` task fsyncs the active segment every `N` ms. It clones the active
  file handle under a short lock and fsyncs the clone on `spawn_blocking`, so appends do not wait
  on the disk lock during the fsync. This bounds the loss window to roughly `N` ms; it does not
  make every acknowledged write durable.

The numbers below use the default shared runtime (`RAFT_CORE_WORKERS` unset). The single-node
bench uses `StorageConfig::new` (`min_voters = 1`), so it measures raw storage performance without
the production four-voter guard. When `RAFT_WAL_FSYNC_MS` is unset, the binary requires at least
four voters; see [`docs/STORAGE.md`](./STORAGE.md) for the durability and peer-recovery contract.
The table reports the median of two runs (2026-11-07); ranges that matter are called out below.

| Workload | every append (`0`) | every 10 ms | every 100 ms | disabled (unset) |
|---|---:|---:|---:|---:|
| e2e sequential `/write` p50 | 3.898 ms | 88.2 µs | 101.1 µs | 87.9 µs |
| e2e sequential `/write` p99 | 4.979 ms | 2.639 ms | 219.1 µs | 270.8 µs |
| e2e sequential throughput | 262.5 writes/s | 7,374 writes/s | 9,495 writes/s | 9,648 writes/s |
| e2e concurrent 1,000 writes | 17.9k writes/s | 34.4k writes/s | 32.8k writes/s | 33.5k writes/s |
| e2e concurrent 100×32 batch | 180.2k orders/s | 221.7k orders/s | 218.7k orders/s | 230.5k orders/s |
| WAL append, 20k entries | 25.9k entries/s | 742k entries/s | 1.43M entries/s | 2.15M entries/s |
| WAL read, 20k entries | 2.84M entries/s | 6.98M entries/s | 7.36M entries/s | 5.66M entries/s |
| WAL reopen, 20k entries | 6.87 ms | 2.94 ms | 2.86 ms | 3.64 ms |

The every-append concurrent-batch row is the noisiest (two runs: 143.7k and 216.7k orders/s);
the 10 ms and 100 ms rows were 216.8-226.7k and 217.9-219.5k. The storage bench is short enough
that a 100 ms interval may not tick before its append phase ends, and the disabled-mode storage
read/reopen numbers are page-cache sensitive.

#### Compared with the 2026-11-06 matrix

| Metric | Previous | 2026-11-07 | Change |
|---|---:|---:|---:|
| every-append sequential p50 | 3.93 ms | 3.898 ms | -0.8% |
| every-append sequential throughput | 267 writes/s | 262.5 writes/s | -1.7% |
| every-append concurrent writes | 18.3k writes/s | 17.9k writes/s | -2.2% |
| 10 ms sequential p50 | 98.5 µs | 88.2 µs | -10.5% |
| 10 ms sequential throughput | 7,459 writes/s | 7,374 writes/s | -1.1% |
| 10 ms concurrent writes | 32.5k writes/s | 34.4k writes/s | +5.8% |
| 100 ms sequential p50 | 84.0 µs | 101.1 µs | +20.4% |
| 100 ms sequential throughput | 9,938 writes/s | 9,495 writes/s | -4.5% |
| disabled sequential p50 | 90.9 µs | 87.9 µs | -3.3% |
| disabled sequential throughput | 8,586 writes/s | 9,648 writes/s | +12.4% |
| WAL append, every append | 26.2k entries/s | 25.9k entries/s | -1.1% |
| WAL append, 10 ms | 815k entries/s | 742k entries/s | -9.0% |
| WAL append, 100 ms | 1.33M entries/s | 1.43M entries/s | +7.5% |
| WAL append, disabled | 1.66M entries/s | 2.15M entries/s | noisy (runs 1.20-3.10M) |

Every-append throughput/latency moved by about 2%, and disabled throughput was 8.0-11.2k
writes/s versus 8.6k previously, so the Tokio fsync worker did not regress the normal paths. The
100 ms p50 moved from 84 to 101 µs, but the previous value sat below both new runs (100.7 and
101.5 µs) and is within this host's run-to-run spread. The one clear change is the **periodic 10 ms tail**: p99 is 2.24-3.04 ms in the new runs.
The previous matrix did not record p99, but an earlier single run measured ~0.30 ms. The first
Tokio implementation held the disk lock during `sync_data` and produced ~4.0 ms p99; cloning the
FD under a short lock reduced that to 2.2-3.0 ms, but filesystem-level write contention remains.
If a multi-millisecond periodic tail matters, use a larger interval or accept the trade-off.

Every-append fsync accounts for about **97%** of sequential write latency; 10 ms periodic fsync
costs about 24% sequential throughput versus disabled in the median (7,374 vs 9,648 writes/s),
while keeping p50 essentially flat. Concurrent writes improve ~1.9x from every-append to the
non-blocking modes because fsyncs overlap across concurrent requests. Read and reopen gains are
partly page-cache residency; the append comparison is the direct measure. With the dedicated
runtime (`RAFT_CORE_WORKERS=2`) and no fsync, the e2e run measured 9,584 writes/s, p50 97.8 µs and
32,416 concurrent writes/s, so the fsync share dominates regardless of runtime topology.

### Async WAL prototype (2026-11-08)

The feature-gated async WAL prototype writes the WAL batch and updates the visible log, then
defers `sync_data` to a Tokio `async-wal` worker; Openraft's `IOFlushed` callback fires only after
the fsync. The storage benchmark queues all 200 batches before awaiting their callbacks, modelling
Raft pipelining. Five runs per mode, 20,000 real order entries in 100-entry batches, 512 KiB
segments:

| Mode | Append throughput | Range |
|---|---:|---:|
| Every append, synchronous | 26,043 entries/s | 25,839-26,314 |
| Every append, async prototype | **172,374 entries/s** | 65,176-192,160 |

The async median is about **6.6x** the synchronous median, but the range is wide: one run only
reached 65.2k while four reached 168k-192k. The worker's fsync batching and filesystem timing
dominate. Read/reopen numbers were similar. This is a storage-only measurement; the
Raft-level A/B follows.

A single-node Raft-level A/B used the same `e2e` suite on the multi-thread runtime, every-append
mode, three runs per configuration. Sequential writes stayed at ~258-260 writes/s in both modes
because each request still waits for `IOFlushed`. Concurrent 1,000-write throughput was 18,344/s
synchronous versus 17,277/s async (median), and 100 x 32 concurrent batches were 152,833 versus
157,414 orders/s. Those differences are within the ~10% run-to-run noise: the async path produced
**no consistent request-path gain** on this single-node macOS host. The storage result comes from
queueing 200 append batches before awaiting callbacks; concurrent Raft requests already overlap
synchronous fsync calls, so operating-system group commit captures most of the available batching.

The prototype is off by default and only supports every-append mode. `tests/cluster/test_storage.rs`
proves the callback waits for fsync, entries are readable before flush, a lost unsynced tail
recovers to the valid prefix, and the log remains appendable; `tests/cluster/test_async_wal.rs`
proves a Raft node commits and reopens with the async path. Productionizing still needs a Linux
multi-node A/B, periodic-mode support, broader crash/failover coverage, and a design that exposes
more append pipelining than the current request path offers.

## Storage-path improvements

The 2026-10-30 audit removed several avoidable copies and stalls from the storage path:

- **WAL append** serializes a borrowed `WalRecordRef` instead of cloning every entry into an owned
  `WalRecord`; the on-disk format is unchanged.
- **WAL recovery** scans each segment sequentially instead of issuing two `pread` calls per record.
- **Log reads** coalesce contiguous records from one append batch into a single `pread`, while
  still handling commit-marker gaps.
- **Snapshot build** captures a consistent content image under the state-machine lock, then
  encodes and writes it after releasing the lock, so apply can continue during large snapshots.
- **Snapshot writes** stream the postcard body through an incremental CRC writer, so no full
  body `Vec` is allocated; snapshot install moves its buffer into the write task instead of
  cloning it.

The storage integration suite (`test_storage`) still covers framing, torn tails, rotation, purge,
truncate, snapshot install/reopen and 20k-record recovery.

### 2026-11-10 storage/transport hygiene

- **WAL byte cap.** `--max-wal-append-bytes` (default 8 MiB, `0` disables) splits one openraft
  apply batch into whole-record chunks under one disk lock and one fsync. A failed chunk rolls the
  active segment back and removes segments created by the batch; the index is updated only after
  every chunk is written.
- **Shared snapshot body.** `StoredSnapshot::data` and `SnapshotData::Memory` hold `Arc<[u8]>`;
  `build_snapshot` and `get_current_snapshot` share the encoded body instead of copying it.
- **Streamed snapshot receive.** `InstallSnapshot` writes chunks to a `snapshot-staging-*` file
  with a running CRC and the 256 MiB cap. The state machine verifies length/CRC/postcard before the
  atomic durable write; staging files are removed on success, failure and startup.
- **OpenRaft version.** `openraft` is now on stable `0.10.2` (upgraded from `0.10.0-alpha.37` to
  `0.10.0` on 2026-11-10, then to `0.10.2` on 2026-12-03). The measurements above were taken on
  `0.10.0`; the network and storage formats are unchanged, but the follower-read payload now carries
  the separate no-op and committed log IDs. The network API returns `AppendResult`; the gRPC
  transport converts to the existing serializable payloads. Stable 0.10 also adds
  `enable_local_lease_read`/`get_local_read_linearizer`, which is an unmeasured read-path follow-up.

The default 8 MiB cap does not split the 100-entry `storage` benchmark batches; its append rate
stayed within the existing run-to-run spread (1.26M-3.30M entries/s over two local runs versus the
2.15M baseline). The cap is a latency/memory bound for unusually large merged appends, not a
change to the common path.

## Engine hardening notes (2026-11-06)

### Implemented choices

- Per-node write admission caps concurrent `/write` and `/write_batch` requests at 1,024 by
  default, returns `429` on overflow and exposes limit/in-flight/peak/admitted/rejected counters
  at `/admission/status`. Lower it to 512 for a tighter tail; 0 disables rejection.
- In every-append mode, one `sync_data` per replicated append batch (split into
  `--max-wal-append-bytes`-bounded writes under the same disk lock), so N entries in one
  AppendEntries RPC cost one fsync; the default no-fsync mode skips the `sync_data`.
- `pread` reads against cached file handles, so replication can read while an append is in flight.
- The order book, event window and dedupe map stay in memory; `apply` does no disk IO.
- gRPC uses bidirectional `AppendStream` for pipelined replication, separate replication,
  heartbeat and snapshot connections per peer, and tuned HTTP/2 flow-control windows/keepalive.
- Snapshots stream in OpenRaft-configured chunks (3 MiB default, 8 MiB cap); `log/state` and
  `snapshot/current.snap` are replaced atomically.
- The event window is bounded by `--max-events` and paged through `/events`; `/read
  orderbook_orders` does not clone it.
- WAL appends avoid per-entry clones, split writes at `--max-wal-append-bytes` under one disk lock and one fsync, recovery scans segments sequentially, contiguous log reads share one `pread`, snapshot encoding/writing runs outside the state-machine lock, and snapshot bodies stream to disk through an incremental CRC writer.
- A gRPC server failure is fatal to `run()`: HTTP is stopped, background tasks are joined and Raft is shut down before the error is returned. HTTP requests are logged once per request.

### Engine limits and known gaps (2026-11-06)

- TLS/mTLS and API authentication are intentionally gateway responsibilities; this process is an internal service.
- Snapshot installation no longer buffers the received body in memory: chunks are staged to a
  `snapshot-staging-*` file under the snapshot directory, checked against the 256 MiB
  `MAX_SNAPSHOT_BYTES` limit, and verified by length/CRC before install. Decoding the postcard
  state still needs one contiguous body plus the in-memory state machine.
- One process/cluster trades one symbol; run one deployment per symbol to scale.

## Data format and wire versions

`Order` prices/quantities, `last_trade_price`, match events, depth/BBO/spread, the JSONL feed and
wire v7 use exact 18-scale fixed-point integers. Snapshot **v11** and wire **v7** are breaking
changes from earlier builds, so recreate data directories when upgrading. See
[`docs/DECIMAL.md`](./DECIMAL.md).

Known gaps and the roadmap are tracked in [`TODO.md`](../TODO.md).
