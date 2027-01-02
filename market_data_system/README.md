# 📡 Market-data system

> **Shared service:** the market-data plane for [Spot](../README.md#spot-service),
> [Perpetual](../README.md#perpetual-service), [Delivery futures](../README.md#delivery-futures)
> and [Options](../README.md#options-service). It serves the spot book/trades/history, the public
> perp, delivery and configured spot-reference `markPrice`/index streams and each discovered
> option contract's public streams.

A standalone service that consumes the engine's deterministic market-data feed
and serves **Binance-style WebSocket streams**. It is a separate process and
crate; the engine's matching, Raft and storage paths are untouched. Perpetual
and delivery-futures targets, plus any spot target with an external reference (such as the
quickstart's `spyiusd`), add the mark-price stream: the service subscribes to the mark publisher
over NATS (HTTP `/v1/mark/{id}` is the fallback) and serves `<symbol>@markPrice` with mark/index
plus source health; perpetual views carry funding while delivery and spot reference views pin
funding/basis fields to zero (V1 mark = index).
Options V1 is implemented: this service carries
each option contract's discovered feed and public streams, while the bounded chain/IV/Greeks
read model lives in `options-pricer`; see the
[options survey](../docs/options/OPTIONS_SYSTEM_SURVEY.md), the
[options design](../docs/options/OPTIONS_SYSTEM_DESIGN.md) and the
[live-contract billboard](../docs/CONTRACT_BILLBOARD.md).

One instance can serve **several instruments**. Each symbol has its own feed
source and shadow state; the WebSocket hub is shared, and a connection owns one
subscription set over `<symbol>@<stream>` keys. Following Binance, switching
symbols is `UNSUBSCRIBE` for the old symbol's topics plus `SUBSCRIBE` for the
new ones **on the same socket** — no reconnect. A client may also hold streams
for several symbols at once (up to 1024 streams per connection).

<p align="center">
  <img src="../docs/market-data-system.png" alt="Market-data WebSocket test page" width="900">
</p>

The page is arranged like a trading terminal: a market summary strip with the
sticky best bid/ask, spread and mid, then the order-book ladder, the candlestick
chart and the recent-trades tape side by side, with diagnostics and raw frames
below. It shows the shared hub in action: one WebSocket connection, per-symbol
readiness and the raw frames. Switching the dropdown unsubscribes the old
symbol's topics and subscribes the new ones without reconnecting. The chart
follows one `kline_<interval>` stream at a time (toggle a kline stream to switch
intervals); a kline subscription first replays the bars the service retained for
that interval (oldest first, at most 1000 per interval), so a page that loads
into a quiet market still draws the session's candles instead of a blank chart. the vendor copy of TradingView Lightweight Charts v5.3.0 lives in
`web/lightweight-charts.js` (Apache-2.0, with `lightweight-charts.LICENSE` and
`lightweight-charts.NOTICE`) and keeps its upstream banner, so the page needs
no CDN. The tape deliberately does not show fees: the public WebSocket follows
Binance's public trade stream, which has no fee field (commission only appears
on private user-data streams). Fees remain available to internal consumers in
the engine's replicated match events and the engine's own wire feed. The demo
launcher serves the public Binance-compatible catalogue; pass `--extensions`
to add the engine's `@sweep`, `@status` and `@lifecycle` streams for internal
diagnostics.

The reference implementation ships **Aeron**, direct **NATS** and JSONL ingestion. For
Kubernetes/AWS EKS, **Profile A (direct Aeron multicast)** is the default implementation; it needs
a multicast-capable platform (Cilium/Isovalent multicast, or Multus with AWS Transit Gateway
multicast), and the default VPC CNI cannot carry it. Direct NATS is the Profile N alternative; the
per-pod Aeron bridge remains design-level. The transport comparison and multicast caveats are in
[`docs/AERON_K8S_MESSAGE_BUS.md`](../docs/AERON_K8S_MESSAGE_BUS.md).
The WebSocket protocol design is in
[`docs/MARKET_DATA_WEBSOCKET.md`](../docs/MARKET_DATA_WEBSOCKET.md) and the feed implementation
plan in [`docs/MARKET_DATA_PLAN.md`](../docs/MARKET_DATA_PLAN.md).

```
engine A (EUR/USD) ── AeronSink ── streams 2001..2007 ──┐
engine B (BTC/USDT) ─ AeronSink ── streams 2001..2007 ──┤  multicast / IPC
                                                        ▼
                                        market-data instance
                     per-symbol AeronSource → assembler → depth conflation
                                                        │
                                          shared WS hub → clients
```

## 🚀 Why Aeron

The production path is built for a live feed, not a request/response API:

- **One exclusive publication per stream** (TRADE, BBO, DEPTH_SNAPSHOT,
  DEPTH_DELTA, LIFECYCLE, STATUS, BAR) from a dedicated publisher thread. A
  large depth snapshot cannot head-of-line-block a trade or status frame.
- **Multicast fan-out**: the engine publishes once and every market-data
  instance subscribes independently. Adding WebSocket clients or service
  instances does not change the engine's publish cost.
- **Never on the matching path**: `apply` only appends the visible-depth
  journal and `try_send`s into a bounded tap. A full queue drops frames and
  emits `GAP`; consensus latency is independent of subscribers.
- **Startup reset:** the engine can emit an empty pre-configuration reset snapshot with `symbol_id: 0` before `ConfigureSymbol`; the feed ignores that frame instead of quarantining the symbol, then accepts the configured-id reset.
- **Generation/readiness gate:** a symbol is not ready until a depth snapshot for the current source generation is accepted. A transport loss/restart, `GAP`, engine epoch change, or watchdog stall increments `source_generation` and holds every non-snapshot frame (trades, BBO, bars, heartbeats) until a snapshot covers the observed frontier; frames from an older engine epoch are discarded. `/discovery/status` exposes `source_generation`/`source_ready`, and `/metrics` adds `source_generations`/`source_gated_frames`/`source_stale_frames`.
- **Aeron idle watchdog:** a 15 s stall triggers exactly one media-driver/client restart and one `source_stalled` signal. A restart that never produces a frame logs a single "still stalled" warning and does not restart again; any received frame starts a new episode. `/metrics` exposes `source_watchdog_trips`.
- **Task-failure supervision:** a critical feed/history/HTTP task that ends unexpectedly makes `/health` return `503` and exits the process for a Kubernetes restart. A per-symbol stop from runtime discovery (contract removal or rotation) disarms its feed guard first, so the controlled drain does not fail the whole service; an unexpected source end still fails closed. This was found by the S4 add/remove drill: a removed option contract used to stop its feed and restart market data, making every symbol `feed_pending` during rediscovery.
- **Deterministic content**: `(symbol_id, stream_id, market_seq, sub_seq)` keys
  are identical on leader, followers, failover and restart, so instances and
  clients can deduplicate and replay safely.
- **Service-side fan-out**: a per-symbol assembler, 100/1000 ms depth
  conflation, one JSON encode per stream message shared as `Bytes`, bounded
  per-connection FIFOs, and close code `1013` for slow consumers.
- **Stateless scale-out**: an instance rebuilds from the periodic reset
  snapshot plus deltas; add instances behind a load balancer without any engine
  involvement.

The feed path handles 500k fills/s under load (495k fills/s, zero drops
at the 8,192-frame tap queue; see [`docs/PERFORMANCE.md`](../docs/PERFORMANCE.md)).
The Aeron transport keeps that same backpressure contract: a slow instance
falls behind and re-syncs from the next snapshot rather than slowing the
engine.

## 🛰️ Run with Aeron (one host, IPC)

```shell
../scripts/market-data-system.sh
```

It builds the engine with `--features market-data-aeron,aeron-precompiled` and this crate with
`--features aeron,aeron-precompiled`, then starts two single-node engines with embedded media
drivers in separate directories: EUR/USD on `127.0.0.1:24801` and BTC/USDT on
`127.0.0.1:24802`. One service on `127.0.0.1:24800` consumes both. Open the test
page at `http://127.0.0.1:24800/` and switch symbols from the dropdown; the
page keeps one WebSocket open and changes subscriptions live. Raw endpoints are
`ws://127.0.0.1:24800/ws/eurusd@bookTicker` and
`ws://127.0.0.1:24800/stream?streams=eurusd@bookTicker/btcusdt@depth@100ms`.

For multiple hosts, run a supervised Aeron media driver on each host (or one
embedded publisher driver plus a driver per service host) and publish each
symbol to its own multicast channel:

```shell
# engine A: EUR/USD
cargo run --release --features market-data-aeron,aeron-precompiled -- \
  --id 1 --http-addr 127.0.0.1:21001 \
  --market-data-aeron-channel 'aeron:udp?endpoint=239.1.2.3:24001' \
  --market-data-aeron-snapshot-every-ms 5000

# engine B: BTC/USDT
cargo run --release --features market-data-aeron,aeron-precompiled -- \
  --id 1 --http-addr 127.0.0.1:21002 \
  --market-data-aeron-channel 'aeron:udp?endpoint=239.1.2.4:24001' \
  --market-data-aeron-snapshot-every-ms 5000

# service (repeat per instance / host); channels and dirs align with --symbol
cargo run --release --manifest-path market_data_system/Cargo.toml --features aeron,aeron-precompiled -- \
  --addr 127.0.0.1:24700 \
  --aeron-channel 'aeron:udp?endpoint=239.1.2.3:24001' \
  --aeron-channel 'aeron:udp?endpoint=239.1.2.4:24001' \
  --symbol eurusd:0:EUR:USD \
  --symbol btcusdt:1:BTC:USDT
```

The engine picks the Aeron sink when `--market-data-aeron-channel` is set. One
exclusive publication per stream prevents a large depth snapshot from
head-of-line-blocking a trade or status frame. A fresh reset depth snapshot is
re-broadcast every `--market-data-aeron-snapshot-every-ms` (default 30 s) so a
service that starts mid-stream can join without waiting for an election.

## 🧾 Run with JSONL (no media driver)

```shell
# engine: write the feed to a local JSONL file
cargo run --release --bin matchengine-raft -- \
  --id 1 --http-addr 127.0.0.1:21001 \
  --market-data-log /tmp/market-data.jsonl

# service: replay the file from the start and follow it
cargo run --manifest-path market_data_system/Cargo.toml -- \
  --market-data-log /tmp/market-data.jsonl \
  --symbol eurusd:0:EUR:USD

# several symbols: repeat --market-data-log once per --symbol, in order
cargo run --manifest-path market_data_system/Cargo.toml -- \
  --market-data-log /tmp/eurusd.jsonl \
  --market-data-log /tmp/btcusdt.jsonl \
  --symbol eurusd:0:EUR:USD \
  --symbol btcusdt:1:BTC:USDT
```

The JSONL log is node-local and debug-only (it duplicates lines when the engine
replays entries after a restart); the assembler dedupes by
`(stream, market_seq, sub_seq)` and a body-flagged reset rewinds state.

## 🛰️ Run with NATS (Profile N)

Direct NATS avoids Aeron media drivers and multicast entirely. The engine
publishes raw wire-v7 frames to `md.<cell>.<feed-group>.<stream-id>`; this
service subscribes to `<prefix>.*` and feeds the same assembler and WebSocket
hub. Core NATS is at-most-once, so reset snapshots and the startup snapshot
request are what make a late or reconnected subscriber whole.

```shell
# terminal 1: NATS Core
docker run --rm -p 4222:4222 nats:2.11-alpine

# terminal 2: engine (build with --features market-data-nats)
cargo run --release --features market-data-nats -- \
  --id 1 --http-addr 127.0.0.1:21001 \
  --market-data-nats-url nats://127.0.0.1:4222 \
  --market-data-nats-subject-prefix md.local.eurusd

# terminal 3: service
cargo run --release --manifest-path market_data_system/Cargo.toml -- \
  --addr 127.0.0.1:24700 --symbol eurusd:0:EUR:USD \
  --nats-url nats://127.0.0.1:4222 \
  --nats-subject-prefix md.local.eurusd
```

`--nats-subject-prefix` is repeatable and aligns with `--symbol`.
`--nats-stream-base` defaults to `2001` and selects the stream ids in the last
subject token. A fresh source requests a snapshot on
`<prefix>.snapshot.request`; the engine answers through the same
`MarketDataSnapshot` path used by Aeron stream 2010.

For Kubernetes, use `k8s_control_plane/deploy/nats.yaml` (a three-pod Core +
JetStream StatefulSet with per-pod PVCs) and set the `MarketDataService`
`spec.transport` to `mode: nats` with `natsUrl`. The renderer derives one
canonical subject prefix per symbol so a fast shard service and the global
terminal service receive the same feed. `scripts/nats-ha-drill.sh` exercises a
pod loss and R3 stream retention against the lab cluster.

## 🔎 Dynamic discovery

The service can add a live symbol without a restart. Registrations are one
versioned document; the Kubernetes path stores a `MarketDataRegistration` CR in
etcd and lists it read-only through the API server, following `metadata.continue`
until the complete registration set is assembled before reconciling; a failed
page or non-advancing token aborts the pass without removals. For bare metal, the durable
choice is a JetStream KV bucket (`--discovery-nats-kv-bucket`), while NATS
announcements and a watched JSON file cover soft-state and test paths. A registration starts the feed,
adds the symbol to the WebSocket catalogue and reports `subscribed` → `ready`
(the first reset snapshot/BBO) → `stale`/`retired` in `/discovery/status`.
Static `--symbol` remains the compatible bare-metal/bootstrap path; in
Kubernetes with `discovery.k8s`, the rendered service is registration-only
(no static `--symbol` args), so spot/perp and option symbols all arrive
through `MarketDataRegistration` and a new contract needs no market-data
rollout (#53b). Registrations also carry additive `price_decimals`/`price_tick`,
`quantity_decimals`/`quantity_step`/`quote_decimals` and identity metadata
(`target_id`, `contract_id`, `market_data_symbol`, `api_symbol`) from
`TradingSymbol`/`OptionSeries`; `/info` exposes canonical camelCase
`priceDecimals`/`priceTick`/`quantityDecimals`/`quantityStep`/`quoteDecimals`
plus the snake_case aliases, flat option terms and `symbol`/`marketDataSymbol`/
`apiSymbol`/`targetId`/`contractId` per symbol so charting, order-book size,
tape and maker clients can render with the engine's advertised precision and
bind the exchange symbol to its feed without using the opaque `symbol_id` (the
market-data wire and TDengine history themselves carry exact decimal strings). An option
registration also carries the mutable
`contract.phase` and `contract.chain_revision` from the operator's
`LiveContract` group projection (#53c); a close-only/settling re-announcement
updates the live document within the same generation (no retire or feed
restart), so `!optionSymbol`, `/discovery/status` and `/info` show the new
phase. `/discovery/status` also aggregates a `groups` object per family
(phase, chain revision, contracts/ready). A configured perpetual mark source waits for its discovered
symbol runtime instead of being dropped at startup. A writer deployment also
materializes dynamic history: the registration ensures the TDengine child
tables, acquires/releases the per-symbol Lease, seeds the builder from
`bar_state` and flushes/seals bars on retirement; a symbol with existing rows
starts from its durable cursor and records a `bar_gaps` notice for the discovery
window. `/klines` and `/bars` resolve discovered and retired symbols through the
history catalogue. Retiring a symbol releases its feed task, task-health entry,
discovery identity tombstone (bounded TTL), history writer maps, spool file
handle and last-value replay caches; only durable TDengine bars and the
lightweight history query catalogue remain. A history writer can opt into per-symbol Kubernetes Leases
(`--history-lease-prefix`); `--history-lease-endpoint` (plus token/CA overrides)
points the Lease client at a mock or out-of-cluster API for failover drills. A
read-only history replica also registers discovered symbols in its query
catalogue, so `/klines`, `/bars` and `/history/status` resolve dynamic contracts
while the writer owns all TDengine mutations. With `--history-lease-prefix`, a
replica that does not own a symbol's Lease keeps its builder and spool warm but
does not flush bars, append revisions/gaps or compact `bar_state` for that
symbol, so running two market-data instances cannot duplicate historical writes.

The supervisor gate is the `market-data-register` binary:

```text
market-data-register --k8s-namespace match-eu-1 \
  --registration-file btc-261225-100000-c.json \
  --market-data-url http://btc-marketdata.match-eu-1.svc:24800
```

It writes the `MarketDataRegistration` CR, then polls every listed instance's
`/discovery/status` until the symbol is `ready` (and `history_ready` unless
`--require-history false`). With `--nats-url … --nats-kv-bucket …` it writes the
same document under the cell-scoped KV key instead of a CR; the service reloads
that key after a restart. Exit 0 means the caller may enable the ledger/BFF
target. `--retire` deletes the CR or KV key and waits until the live symbol is
gone.
`k8s_control_plane` exposes the same view to the manager console at
`GET /api/v1/market-data-services/{name}/symbols` (`live symbols` tab).

Flags: `--discovery-k8s`, `--discovery-k8s-api`, `--discovery-k8s-namespace`,
`--discovery-k8s-poll-ms`, `--discovery-k8s-token-file`,
`--discovery-k8s-ca-file`, `--discovery-k8s-selector`, `--discovery-cell`,
`--discovery-ttl-ms`, `--discovery-grace-ms`, `--discovery-max-symbols`,
`--discovery-retry-ms`, `--discovery-retry-max-ms` (exponential backoff for transient
feed-start quarantine recovery), `--discovery-file`, `--discovery-state`, `--discovery-nats-url`,
`--discovery-nats-kv-url`, `--discovery-nats-kv-bucket`,
`--discovery-nats-kv-replicas` (use 3 on the three-pod NATS cluster) and
`--discovery-nats-feed-url`; the latter selects the NATS feed server for
discovered NATS symbols. The KV bucket is authoritative and cannot be combined
with the file or Kubernetes registry. The
[`MARKET_DATA_DISCOVERY.md`](../docs/MARKET_DATA_DISCOVERY.md) design owns the
protocol, validation and failure model; `k8s_control_plane/deploy/crds.yaml`
defines the CRD and `MarketDataService.spec.discovery.k8s` renders the token,
RBAC and API-server egress.

## 🧩 Binance Options API compatibility

The [Binance Options API design](../docs/options/OPTIONS_BINANCE_API.md) specifies public
`/eapi/v1` market-data endpoints for this service: `ping`, `time`, `depth`, `trades`, `klines`, `mark`,
`ticker` and `index`; `exchangeInfo`, `openInterest` and `exerciseHistory` come from the options
read model. The WebSocket surface is `/market/stream` and `/public/stream` with the current
Binance stream names (`optionTrade`, `depth`, `bookTicker`, `kline`, `optionMarkPrice`,
`!index@arr`, `!optionSymbol`, `optionOpenInterest`, `optionTicker`), plus the existing `/ws` and
`/stream` aliases. The service maps the engine `TRADE`/`BBO`/depth/bar feed and the pricer mark
view to Binance payloads; `/market/stream`, `/public/stream`, the option aliases,
`optionMarkPrice`, `!index@arr`, `!optionSymbol`, `optionTicker` and `optionOpenInterest` are
implemented. The
native hub protocol stays unchanged. The signed `/eapi/v1` REST subset is implemented by the order
BFF (`order_system/src/eapi.rs`).

## 📼 Archive and replay

`--archive-dir <dir>` records every message the service consumes to
`<dir>/<symbol>.jsonl`. The file uses the engine's JSONL shape, so it can be
inspected with the existing tooling and replayed without a media driver:

```shell
# record while serving a live Aeron or JSONL source
cargo run --manifest-path market_data_system/Cargo.toml --features aeron,aeron-precompiled -- \
  --addr 127.0.0.1:24700 \
  --aeron-channel 'aeron:ipc' \
  --symbol eurusd:0:EUR:USD \
  --archive-dir /var/lib/market-data/archive

# replay the archive; no --aeron-channel or --market-data-log
cargo run --manifest-path market_data_system/Cargo.toml -- \
  --addr 127.0.0.1:24700 \
  --symbol eurusd:0:EUR:USD \
  --replay-dir /var/lib/market-data/archive
```

Archives are append-only per symbol. Each line is flushed before the message is
served, so a crash leaves a complete prefix; use a fresh directory per capture
or truncate the old file before reusing a path. `--archive-dir` and
`--replay-dir` are mutually exclusive, and replay cannot be combined with a
live source.

### External media driver

For a supervised driver instead of `--aeron-embedded-driver`:

```shell
# terminal 1: driver
AERON_DIR=/dev/shm/aeron-$USER aeronmd

# terminal 2: engine and service; the same directory is used on both sides
AERON_DIR=/dev/shm/aeron-$USER cargo run --release --features market-data-aeron,aeron-precompiled -- \
  --id 1 --http-addr 127.0.0.1:21001 \
  --market-data-aeron-channel 'aeron:ipc' \
  --market-data-aeron-dir /dev/shm/aeron-$USER

AERON_DIR=/dev/shm/aeron-$USER cargo run --manifest-path market_data_system/Cargo.toml \
  --features aeron,aeron-precompiled -- \
  --addr 127.0.0.1:24700 --aeron-channel 'aeron:ipc' \
  --aeron-dir /dev/shm/aeron-$USER --symbol eurusd:0:EUR:USD
```

For multicast, use one `aeron:udp?endpoint=<group>:<port>|interface=<nic>`
channel per symbol on the engine and the matching channel on every service
instance. Each instance receives the same frames independently; no service
state is shared.

### Heartbeat and snapshot requests

The engine re-broadcasts a reset depth snapshot every
`--market-data-aeron-snapshot-every-ms` (default 30 s) and emits a diagnostic
`STATUS` heartbeat with the reserved `HEARTBEAT_SUB_SEQ` every
`--market-data-aeron-heartbeat-ms` (default 1 s) when no frame was applied.
The service exposes the heartbeat on `@status`; a silent feed is therefore
visible without waiting for a trade.

Stream 2010 (base + 9) is the one subscriber-to-engine path. When a WebSocket
client subscribes to depth/bookTicker while the service cache is empty or marked
stale, the service sends a fixed 24-byte `MSRQ` v1 request. The engine captures
the current book under the state-machine lock and queues a reset snapshot through
the same processor path as the periodic broadcast. If the request publication is
not connected yet, the service retains the request and retries it; the periodic
snapshot remains the fallback if the request cannot be delivered.

### Linux external-driver/multicast validation

`scripts/aeron-linux-lab.sh` automates the Linux validation on OrbStack. It
builds the engine with `--features market-data-aeron,aeron-precompiled` and the demo with
`--features aeron,aeron-precompiled`, then runs a separate driver process
(`market_data_system/src/bin/aeron_driver.rs`, a small Rust equivalent of
`aeronmd` using the same Aeron C media driver) for two scenarios:

```shell
../scripts/aeron-linux-lab.sh ipc
../scripts/aeron-linux-lab.sh multicast
../scripts/aeron-linux-lab.sh all
```

The script uses OrbStack's x86_64 Linux userland (Rosetta) because `rusteron`
0.2.13 publishes precompiled Linux static libraries only for x86_64. A native
aarch64 build needs CMake >= 3.30 and a source build; that is not part of the
script. The container has a 1 GiB `/dev/shm`, `NET_ADMIN`, and its own network
namespace; the multicast scenario uses `239.1.2.3:24001` on `lo`.

For the manual IPC check, use the helper binary instead of `aeronmd`:

```shell
# terminal 1: supervised driver
AERON_DIR=/dev/shm/aeron-ipc \
  cargo run --release --manifest-path market_data_system/Cargo.toml \
    --features aeron,aeron-precompiled --bin aeron_driver

# terminal 2: engine
AERON_DIR=/dev/shm/aeron-ipc cargo run --release --features market-data-aeron,aeron-precompiled -- \
  --id 1 --http-addr 127.0.0.1:21001 \
  --market-data-aeron-channel 'aeron:ipc' \
  --market-data-aeron-dir /dev/shm/aeron-ipc

# terminal 3: service
AERON_DIR=/dev/shm/aeron-ipc cargo run --release \
  --manifest-path market_data_system/Cargo.toml --features aeron,aeron-precompiled -- \
  --addr 127.0.0.1:24700 --aeron-channel 'aeron:ipc' \
  --aeron-dir /dev/shm/aeron-ipc --symbol eurusd:0:EUR:USD
```

For multicast, start one supervised driver per process, give the engine and
each service its own `--aeron-dir`, and point them at the same group. Keep
`|interface=<nic>` on the engine publisher, but omit `interface=` from every
market-data subscriber channel (for example
`aeron:udp?endpoint=239.1.2.3:24001`): subscribers bind the wildcard address so
two co-located instances both receive every multicast frame. The script starts
three drivers: one for the engine and one for each of two service instances.
`--aeron-embedded-driver` starts **one** driver per symbol (each symbol owns its Aeron directory and can restart its driver independently);
pass a repeatable `--aeron-stream-base` aligned with `--symbol` when the symbols
come from engine processes with different feed bases. For Kubernetes, put
`|interface={pod_ip}` in the `MarketDataService` channel; the control-plane
renderer expands `{pod_ip}` to the pod's `POD_IP`. Do not use `interface=eth0`:
the static Aeron build does not resolve the interface name and the publication
stays backpressured. The process handles
SIGTERM/SIGINT, stops the HTTP/WebSocket server gracefully and then stops an
embedded driver, which is what the Kubernetes `preStop` drain relies on.

Expected result: both service `/ready` endpoints return `200`, both `/metrics`
counters advance for the same order flow and include a per-symbol
`symbols` object (`ready`, `last_ts_ms`, `streams`, `subscribers`), a WebSocket `@depth@100ms` client gets
a `depthSnapshot` immediately on subscribe (via stream 2010) rather than waiting
for the periodic snapshot, a 300-order burst produces exactly the same 300
trade WebSocket frames on both receivers with zero decode/loss/gap/broadcast-lag
counters, and killing one service does not affect the other. The embedded-driver
`tests/aeron.rs` suite also starts two single-node subscribers, publishes a
256-trade burst, and asserts byte-identical WebSocket frames plus healthy
metrics.

### Replica verification and `/metrics` runbook

A load-balanced deployment is only healthy when each replica is independently ready and serving
the same deterministic content. Use these signals:

- `GET /health` — `200` means the critical tasks (feed, history writer/spool/REST, HTTP) are
  alive. `503` means a task exited or the process is failing closed; Kubernetes should restart it.
  Do not use `/ready` as a liveness probe. With history enabled the body also carries a `history`
  block (TDengine breaker state, writer lag, dropped-event/row counters, `ready`/`degraded`); a
  TDengine outage keeps liveness `200`, reports `status: "degraded"` and keeps the writer spooling
  rather than crash-looping the pod.
- `GET /ready` — `200` means every configured/discovered symbol has accepted a snapshot for its
  current source generation, has a fresh heartbeat and has no sticky semantic error, and (with
  history) TDengine is reachable and the writer has no blocked/input-incomplete windows, dropped
  trade events or seal lag beyond `--history-max-seal-lag-secs`. The response includes the same
  `history` readiness block, plus per-symbol `symbol_id`, `synthetic`, `streams` and `subscribers`
  so the manager's live-symbol monitor can populate subscriber counts and label pseudo streams
  without polling `/metrics`. A `503` pod must be drained from the load balancer; the other
  replicas keep serving.
- `GET /info` and `GET /ready` remain service/ops and discovery endpoints. The terminal reads
  product metadata from the BFF `exchangeInfo` documents and per-symbol readiness from the
  `/md/ws` `status` frame; it does not poll `/md/info` or `/md/ready`.
- `GET /metrics` — JSON. The global counters are per-instance; the `symbols.<symbol>` object is
  the replica-comparable state:
  - `ready`, `snapshot_seen`, `source_ready`, `depth_stale`, `source_generation`;
  - `last_ts_ms` and `event_watermark_ms` (the same applied frame should produce the same values);
  - `streams` and `subscribers` for the same client subscription set;
  - `history` when the writer/history tier is enabled: `store` breaker counters
    (`circuit_open`, `consecutive_failures`, `rejected`, `timed_out`, `total_failures`,
    `last_error`, `query_timeout_ms`), writer summary (`lagging_symbols`, `blocked_windows`,
    `pending_rows`, `input_incomplete_symbols`, `max_seal_lag_ms`), and `dropped_events`,
    `watermark_drops`, `dropped_rows`, `recovered_windows`, `gaps_detected`.

A quick diff across two pods:

```sh
for url in http://md-0:24800 http://md-1:24800; do
  curl -fsS "$url/metrics" | jq -c     '{ready:.symbols.eurusd.ready,
      snapshot:.symbols.eurusd.snapshot_seen,
      source_ready:.symbols.eurusd.source_ready,
      generation:.symbols.eurusd.source_generation,
      last_ts:.symbols.eurusd.last_ts_ms,
      watermark:.symbols.eurusd.event_watermark_ms,
      streams:.symbols.eurusd.streams,
      subscribers:.symbols.eurusd.subscribers,
      gaps, resyncs, source_losses, slow_closes}'
done
```

Compare `ready`/`snapshot`/`source_ready`/`generation`/`last_ts`/`watermark` after both replicas
have caught up. Do **not** expect `connections`, `queue_bytes`, `queue_depth`, `broadcast_lag`,
`encode_ns_total` or `frames_encoded` to match; they are per-instance load counters. A
`source_generation` difference is expected after a transport loss on one replica: wait for that
replica's `snapshot_seen`/`source_ready` to recover and for `last_ts` to catch up before comparing
payloads.

Diagnosis:

- `feed_identity_rejections` or `feed_stream_mismatches` in `/metrics`, or `semantic_error` in
  `/ready` — configuration/feed mismatch; fix the symbol id, stream base or channel before adding
  traffic.
- `source_losses`, `source_reconnects`, `gaps`, `resyncs` — recovery activity. A steady increase
  with no `source_ready` recovery means the upstream feed is still down.
- `source_gated_frames`/`source_stale_frames` — frames held or dropped while waiting for a fresh
  snapshot; expected during recovery, not indefinitely.
- `slow_closes`, rising `queue_bytes`/`queue_depth` or `broadcast_lag` — a slow consumer is
  accumulating queued frames; inspect the connection and the conflation settings.
- `history_lagging_symbols`, `history_blocked_windows`, `history_gaps_detected`,
  `history_dropped_events` (real trade-tap drops), `history_watermark_drops` (advisory coalescing,
  not data loss), `history_dropped_rows`, `history_recovered_windows` and `/history/status` —
  history writer lag or gaps; this does not stop live WS delivery. The top-level `history` object
  reports the TDengine breaker: queries time out at `--tdengine-query-timeout-ms`, the breaker
  opens after `--tdengine-failure-threshold` transient failures and backs off exponentially from
  `--tdengine-retry-ms` to `--tdengine-retry-max-ms`.

The deterministic parity proof is
`cargo test --manifest-path market_data_system/Cargo.toml --test parity`: two instances receive
the same frames and must emit identical `trade`, `bookTicker`, `depthSnapshot`, `depthUpdate` and
`kline` payloads and the same stable per-symbol metrics.

**Lab-verified on OrbStack x86_64:**

- IPC: external driver plus engine/service; service ready `200`; `snapshot_requests=1`;
  the first `depthSnapshot` arrived in ~0.06 s with the configured bid/ask book.
- Multicast: three external drivers and two independent service instances; both
  ready `200`; both metrics advanced on the same order flow; both depth clients
  received a populated `depthSnapshot`; killing one service left the other ready
  and receiving.
- The first stream-2010 request can arrive before its Aeron publication has
  connected. The source keeps that request pending and retries it instead of
  dropping it.
- A freshly created Aeron subscription can occasionally miss the image
  registration race and receive no fragments. The source runs a 15 s idle
  watchdog: the first stall sends one `source_stalled` signal and rebuilds the
  subscription/media driver once; a second stall without a frame logs one
  "still stalled" warning and stops restarting. Any received frame starts a new
  episode. This also recovers a feed after an engine leader transfer.
  Engine publishers keep `interface={pod_ip}`; market-data receivers strip the
  parameter and bind wildcard so several pods on one node can join the same
  group.
- **Kubernetes:** a single-node OrbStack engine pod -> market-data
  pod feed is live (`/ready` 200, `MarketDataService.status.phase=Ready`) when
  the channel uses `interface={pod_ip}`; the control plane expands it to each
  pod's `POD_IP`. `interface=eth0` starts but never emits multicast and the
  engine publication stays backpressured. Cross-node Kubernetes multicast is
  still unverified.

This validates the external-driver and multicast **code paths on a single
Linux host/network namespace**. Cross-host multicast on a real fabric remains a
deployment-network check, not a code-path check. The embedded-driver path is
also covered by `cargo test --features aeron,aeron-precompiled --test aeron` on development hosts.

### Real NATS/Aeron ingestion parity

`tests/transport_fanout.rs` feeds the same deterministic four-stream load
(trade, bookTicker, kline and 20-level reset depth snapshots) through real
`NatsSource` and `AeronSource` ingestion into eight WebSocket clients and
asserts identical per-stream frames, byte counts and zero decode/loss/gap/lag
counters for both transports. Set `NATS_URL` to use a real NATS server; without
it the test starts an in-process Core protocol broker. Scale the load with
`TRANSPORT_FANOUT_CLIENTS` and `TRANSPORT_FANOUT_CYCLES`:

```shell
NATS_URL=nats://127.0.0.1:4222 TRANSPORT_FANOUT_CLIENTS=8 TRANSPORT_FANOUT_CYCLES=2048 \
  cargo test --manifest-path market_data_system/Cargo.toml \
    --features aeron,aeron-precompiled --test transport_fanout --locked -- --nocapture
```

Each Aeron stream subscription runs an `AeronFragmentAssembler` before wire
decoding, so depth snapshots above the default MTU are reassembled rather than
rejected as malformed frames.

### WebSocket fan-out benchmark

```shell
cargo bench --manifest-path market_data_system/Cargo.toml \
  --bench ws_fanout -- --clients 64 --updates 5000 --rate 5000
```

Measured on the reference macOS host (loopback, channel source, `bookTicker`):
64 clients delivered 110,649 frames (1,728.9/client) at 110,571 frames/s at a
5k/s offer rate; at 20k/s the effective fan-out was 186,217 frames/s with more
latest-value coalescing. A 16-client, 20k offers/s run delivered 158,052
frames/s. The aggregate tier and 200-level/combined frame-byte evidence is in
[`docs/PERFORMANCE.md`](../docs/PERFORMANCE.md#websocket-aggregate-tier-and-frame-byte-budget-18b-2026-12-09);
`ws_soak` accepts connection/subscription/queue limits, connect retry/stagger and chunked
subscriptions for those runs.

Local `ws_soak` seeds a depth snapshot and emits all four public stream kinds by default
(`--payload mixed`; alternatives `bookTicker`, `trade`, `kline`, `depth-update`, `depth-snapshot`
and `combined`). `--snapshot-levels` controls the synthetic depth size, `--slow-pause-ms` and
`--slow-fraction` tune the `slow` phase (its clients stop reading, are closed with `1013`, then
reconnect for a resync snapshot), and `--read-deadline-ms` keeps quiet streams from blocking the
driver. Example local soak commands and the 2026-12-15 B7/B8 results are in
[`docs/PERFORMANCE.md`](../docs/PERFORMANCE.md#local-soak-and-18b-large-frameslow-consumer-follow-ups-18a-2026-12-15).

`bookTicker` is a latest-value stream, so slow clients intentionally
coalesce older updates. The full table and caveats are in
[`docs/PERFORMANCE.md`](../docs/PERFORMANCE.md#websocket-fan-out-2026-11-10).

## 🔌 Streams

The default catalogue is the Binance spot set. `--extensions` adds the
engine-only streams; a public deployment should leave it off unless its clients
know about them. Binance-compatible streams carry no fees, match errors, log
indices or order sequences. Trade `t` is a deterministic id derived from the
fill's `(log index, ordinal)`, so it stays unique and stable across replicas and
restarts.

| Stream | Payload |
|---|---|
| `<symbol>@trade` | Binance spot trade: `e`, `E`, `s`, `t`, `p`, `q`, `T`, `m` (no fees; fees stay internal) |
| `<symbol>@bookTicker` | Binance spot book ticker: `u`, `s`, `b`, `B`, `a`, `A` |
| `<symbol>@depth@100ms` / `@1000ms` | conflated `U`..`u` diff depth, absolute levels |
| `<symbol>@depth5/10/20@100ms` / `@1000ms` | partial book depth (`lastUpdateId`, `bids`, `asks`, plus `s` for raw multi-symbol connections) |
| `<symbol>@kline_<interval>` | Binance kline: `e`, `E`, `s`, `k.{t,T,s,i,o,c,h,l,v,n,x,q}` |
| `<symbol>@markPrice` / `@markPrice@1s` | perpetual, delivery or spot-reference mark/index: `e` (`markPriceUpdate`), `E`, `s`, `p` (mark), `i` (index), `P` (estimated settle; the index in V1), `r` (funding; zero for delivery and spot references), `T` (next funding; zero for delivery and spot references), plus additive `epoch`/`healthy`/`reason`/`sources` |
| `<underlying>@optionMarkPrice` | one frame per option contract per tick (not conflated; the stream key is the underlying and `s` is the contract): `e`, `E`, `s` (contract symbol), `mp`/`mark`, `last`, `volume`, `i` (underlying index), `iv`, `bidIv`/`askIv`, Greeks, `im`/`mm` (stress margin), `bo`/`ao`/`bq`/`aq` (live BBO), `epoch`, `h` |
| `<underlying>@optionMarkPrice@batch` | additive batched form of the same tick: `e:"optionMarkPriceBatch"`, `E`, `i` (underlying index), `u`, `epoch`, `h`, `reason`, `marks:[{s, contract, mp/mark, last, volume, iv, bidIv/askIv, Greeks, im/mm, bo/ao/bq/aq}]`; one frame per tick, cached for replay to late subscribers |
| `!index@arr` | options underlying index array: `[{"e":"indexPriceUpdate","E", "s", "i", "p"}]` |
| `!optionSymbol` | options contract phase event: `e`, `E`, `s`, `ps` (`LISTED`/`TRADING`/`CLOSE_ONLY`/`EXPIRED`/…) |
| `<symbol>@optionTicker` | options 24 h rolling ticker: `b/B/a/A`, `o/h/l/c`, `v/q`, `n`, `w` |
| `<underlying>@optionOpenInterest@<exp>` | options open interest: `s`, `expiration`, `sumOpenInterest`, `sumOpenInterestUsd`; sequenced per contract, not conflated; cached latest batch replays on subscribe |
| `!miniTicker@arr` | all-market 24 h mini-ticker array (`24hrMiniTicker`: `E`, `s`, `c`, `o`, `h`, `l`, `v`, `q`), refreshed every `--all-market-interval-ms` |
| `!ticker@arr` | all-market 24 h ticker array (`24hrTicker`: adds `p`, `P`, `w`, `x`, `b/B/a/A`, `O`, `C`, `n`), same cadence |
| `<symbol>@sweep` | one taker with all fills (engine extension) |
| `<symbol>@status` | engine watermark, epoch, leader (engine extension) |
| `<symbol>@lifecycle` | visible order lifecycle, no fees/errors (engine extension; `--no-lifecycle` hides it) |
| `resync` notice | sent on a gap/reset before a fresh snapshot (engine extension) |
| `depthSnapshot` | subscribe-time full book (engine extension; Binance clients would fetch REST depth) |

Options marks use `--options-mark-underlying <code> --options-mark-underlying-id <id>
[--options-mark-url <base>] [--options-mark-nats-subject <subject>]` (or
`MarketDataService.spec.optionsMark`). The service subscribes to the pricer `MarkView` (HTTP
`/v1/mark/<id>` is the fallback), matches each entry to its discovered contract by the public
`symbol`, merges the live BBO when that runtime is ready, and publishes one
`<underlying>@optionMarkPrice` frame per pricer mark (built only when the singular stream has
subscribers) plus the additive `<underlying>@optionMarkPrice@batch` frame carrying every contract
mark per tick and `!index@arr`. The batch frame is cached for replay to late subscribers. These
streams are sequenced, not latest-value: the terminal profile must not conflate the per-contract
frames into one. A lagging discovery runtime does not drop the frame; it only means the frame has
no BBO until the runtime catches up. A quiet source republishes the last view with `h:false`; the
synthetic `<underlying>`/`!index` owners never gate `/ready`. The perpetual `markPrice` stream is the public
projection of the private `perp-mark` service; delivery marks come from each cell's
`delivery-mark` service through the same `markSources` path and publish the same latest-value
`<symbol>@markPrice` frame. Spot symbols use that path for an external reference publisher (the
quickstart's `spyiusd` polls `quick-spyi-index` and `xauusd` polls `quick-xau-index` over HTTP,
and both emit `healthy:false` when stale).
The primary path is NATS:
`--mark-nats <symbol>:<instrument>:<subject>` (repeatable, with `--nats-url` or
`--mark-nats-url`), which subscribes to the subject the publisher writes the
latest `MarkView` to. `--mark-url <symbol>:<instrument>:<base-url>`
(repeatable) is the HTTP fallback; after three quiet poll intervals the service
polls `<base-url>/v1/mark/<instrument>`, and with no HTTP URL it republishes
the last view as unhealthy instead of freezing it. The stream is latest-value
and silent for a symbol without a configured source. Marks remain off the
ledger. With `--history`, healthy ticks are also recorded in TDengine and
served through the Binance-shaped `/fapi/v1/premiumIndex`,
`/fapi/v1/indexPriceKlines` and `/fapi/v1/markPriceKlines` endpoints.

A terminal-profile `trade` subscription first replays the last 50 cached prints
(oldest first, then live frames) so the tape is not blank until the next fill.
Those frames carry the additive `"snapshot": true` field; live prints do not.
Binance's own `<symbol>@trade` stream is live-only and exposes recent prints
through the separate `trades.recent` WebSocket request (default 500, maximum
1000) or `GET /api/v3/trades`; both return chronological, oldest-first records.
This service matches that record shape and order, with a fixed 50-print cache.
The fast single-symbol `/ws/<symbol>@trade` profile stays live-only, like
Binance's stream. If a replay and a live print overlap at the subscription
boundary, deduplicate by `t` (the terminal and test page do). The aggregated
`!miniTicker@arr` and `!ticker@arr` streams publish a fresh sorted array of
every live non-synthetic symbol on the configured cadence and keep the latest
array for an immediate subscribe-time snapshot.

Subscribe with Binance control messages:

```json
{"method":"SUBSCRIBE","params":["eurusd@bookTicker","eurusd@depth@100ms"],"id":1}
{"method":"UNSUBSCRIBE","params":["eurusd@depth@100ms"],"id":2}
{"method":"LIST_SUBSCRIPTIONS","id":3}
```

The subscription set belongs to the connection, not to a server-side "current
symbol". Switching symbols means unsubscribing the old symbol's topics and
subscribing the new ones; the socket stays open. Every data payload carries
`s` (lowercase symbol), so a client can also hold streams for several symbols at
once and route each frame by `s`. Fees, match errors, log indices and order
sequences never appear on the public WebSocket; they are execution details and
remain internal to the engine.

Raw URLs (`/ws/<stream>`), combined streams (`/stream?streams=a/b`, wrapped in
`{"stream":...,"data":...}`), subscribe-time snapshots for `bookTicker`,
`depth` and `kline`, ping/pong, a 24-hour connection lifetime, a 1024-stream
cap, a 1024-message FIFO and close code 1013 for slow consumers. Every
`SUBSCRIBE`/`UNSUBSCRIBE`/`LIST_SUBSCRIPTIONS` control frame echoes its request
`id` (`{"result":null,"id":…}` or `{"result":[...],"id":…}`); errors carry
`{code,msg,id}` with `0` for unknown/invalid streams and `2` for fast-profile
symbol mismatch or subscription-limit rejection.

### Two WebSocket profiles

Binance has two protocol families, not a fast/terminal split: **WebSocket
Streams** (`wss://stream.binance.com`, market-data push, raw/combined, 1024
streams and 5 client messages per second per connection) and the
**WebSocket API** (`wss://ws-api.binance.com/ws-api/v3`, request/response for
trading, account and market-data queries). SBE Market Data Streams are a binary
variant of Streams with the same 1024/5 limits. Binance supports many symbols on
one Streams connection (`SUBSCRIBE btcusdt@bookTicker`, `ethusdt@bookTicker`) and
also offers all-market aggregate streams such as `!miniTicker@arr`; it does not
define a separate terminal socket.

We keep the Binance control protocol but enforce two server-side profiles:

| Profile | Endpoint | Symbol scope | Stream cap | Delivery |
|---|---|---|---:|---|
| **Fast** | `/ws/<symbol>@<stream>` | exactly one symbol, fixed by the path | 32 | exact; no display conflation; intended for API/algo clients |
| **Terminal** | `/ws` + `SUBSCRIBE`, or `/stream?streams=...` | multi-symbol | 1024 | conflates `bookTicker` and partial depth to `--terminal-conflation-ms` (default 100 ms); the newest held value is flushed at the deadline or budget refill; sequenced streams stay exact |

Set `--fast-only` on a shard-local deployment to disable the terminal routes: `/ws` and
`/stream?streams=...` return `404` (`{"code":"fast_only"}`), while
`/ws/<symbol>@<stream>` keeps working. A global terminal deployment omits the flag and can
subscribe to several shard feeds at once by repeating `--aeron-channel` and
`--aeron-stream-base` per symbol.

A fast connection rejects a `SUBSCRIBE` for a different symbol with Binance
error code `2`; use `/stream` for multi-symbol. Terminal clients should prefer
the conflatable streams for large symbol sets; a slow terminal consumer still
gets close code `1013` rather than stalling the fast feed. The
`terminal_conflated` and `terminal_throttled` counters count latest-value frames
deferred by the conflation window or budget, not frames lost: the newest value
is flushed at the deadline or budget refill. All connections share one hub and
one process, so every pod serves every configured symbol and one terminal socket
can observe all of them.

The control protocol also follows Binance's request-id rules (64-bit integer,
alphanumeric string up to 36 characters, or `null`), echoes the id unchanged,
returns top-level `{"code","msg","id"}` errors, and allows 5 client control
messages per second.

### Native arm64 image

The rusteron 0.2.13 prebuilt Linux libraries are x86_64-only. For a native
Apple Silicon/arm64 image, build Aeron from source (omit the
`aeron-precompiled` feature) with CMake >= 3.30 and `rustfmt` present:

```sh
docker build --platform linux/arm64 \
  -f market_data_system/docker/k8s.Dockerfile \
  -t matchengine-marketdata:aeron-arm64 .
```

The Dockerfile installs CMake 3.31 and builds `--features aeron`. The
`aeron-precompiled` feature remains available for macOS and Linux x86_64.

## 🧭 Depth synchronization

For REST fallback after a `resync`, the market-data service itself serves
`GET /api/v3/depth` and `GET /fapi/v1/depth` from the same shadow book and
`lastUpdateId` boundary as WS snapshots (`503` while depth is stale), and the BFF
exposes public snapshots that share the same replicated book/event window: `GET /api/v3/depth`, `/api/v3/trades`,
`/api/v3/historicalTrades`, `/api/v3/aggTrades`, `/api/v3/klines` and
`/api/v3/ticker/24hr|bookTicker` for spot; `/fapi/v1/depth`, `/fapi/v1/trades`,
`/fapi/v1/aggTrades`, `/fapi/v1/klines`, `/fapi/v1/ticker/24hr|bookTicker`,
`/fapi/v1/premiumIndex`, `/fapi/v1/fundingRate` and `/fapi/v1/openInterest` for
perps; `/eapi/v1/depth`, `/eapi/v1/trades`, `/eapi/v1/historicalTrades` and
`/eapi/v1/klines` for options. On `resync`, clear the local book, take a REST
depth snapshot (or wait for the next `depthSnapshot`) and resume with the
`lastUpdateId`/`U`/`u` rules below.

Depth payloads use a 1-based update id (`market_seq + 1`). A subscribe-time
`depthSnapshot` carries `lastUpdateId`; clients apply Binance rules: drop
`u <= lastUpdateId`, require `U <= lastUpdateId + 1 <= u` for the first update,
then `U == previous u + 1`; a `resync` notice means re-snapshot. The engine
emits one depth message per mutating entry, with an empty level list when no
visible level changed (rejections, parked stops, no-op purges). The service
advances the window's `U`/`u` range on an empty delta without publishing an
empty frame, and widens `U` to `previous u + 1` when a coarser window or the
other speed already covered intervening ids, so the emitted range stays
contiguous.

## 📊 Historical bars (TDengine)

`--history` enables the TDengine-backed tier described in
[`docs/HISTORICAL_BARS.md`](../docs/HISTORICAL_BARS.md). The writer is one process
that consumes the same typed trade tap as the live feed and stores sparse traded
`1s` rows plus `1m` and `5m` rollups in `bars_1s`/`bars_1m`/`bars_5m`
(`DECIMAL(38,18)`, `PRECISION 'us'`). Every value is written as canonical
18-decimal text and read back with `CAST(... AS VARCHAR)`; no `f64` or 96-bit
client decimal is involved. `30m` and other 5-minute multiples roll up from
`bars_5m` when present and fall back to `bars_1m`; the `1m` → `5m` → `30m`
chain has a field-by-field unit test against a direct `1m` → `30m` rollup. Finality (`x`) always comes from the
deterministic event-time watermark, never from wall time, a heartbeat or a sealed child, so the open
30m window stays open. Idle STATUS heartbeats and reset snapshots are excluded from the watermark,
and `/history/status` plus `/ready` expose lag and `authoritative_finality`. TIMESTAMP/BOOL decoding
is strict, rollup source probes are range-local and return `503` on failure, wholly expired ranges
return `410` from verified `KEEP`, and a row outside `DECIMAL(38,18)` is quarantined without
blocking valid siblings. A jump between trade log positions is **not** treated as lost input
(non-trade Raft entries are normal); only a GAP frame, a typed source-loss/decode signal or a
dropped trade event marks the symbol incomplete. Dropped advisory watermarks are counted separately
in `history_watermark_drops` and never create input-loss gaps. Plain writer lag writes no durable
gap. Startup and `/history/status` (including read-only replicas) load durable open gaps through
bounded `LIMIT` pages (reconciliation probes at most a small batch of symbols per tick) and hold
finality while any remain; only an exact sealed-window rewrite closes a local late-window or poison
gap, so an input-loss range stays open until an explicit exact repair. Degenerate loss
notices no wider than 1 µs (legacy `0..1 µs` and same-watermark washed-out `feed input lost` rows)
are ignored, and initial discovery after a restart resumes durable history without a self-inflicted
discovery gap. Ingest validation rejects non-positive OHLC prices and negative volumes before SQL
construction, and `/klines` never fabricates zero-priced pre-listing candles (quiet windows only
carry a previous close once a real row exists). The `1s` writer batches nearby pending rows for at
most `--history-flush-delay-ms` (default 2 s) into one subtable upsert while `1m`/`5m` keep their
tick/boundary schedule; pending rows are bounded and all rows are flushed on shutdown/removal. A
`bar_state` row is written immediately on startup/shutdown, interval-boundary crossing, revision,
gap/recovery or lease/fence change, and routine watermark progress is checkpointed at most every
`--history-checkpoint-interval-ms` (default 5 s). It still writes only when its values change, not
every second for idle symbols. The writer compacts `bar_state` to its newest row per symbol on
`--history-state-prune-interval-secs`, and prunes closed gap notices older than
`--history-gap-retention-days` (open-gap symbols are skipped so a hole cannot be deleted). Each
TDengine query has a `--tdengine-query-timeout-ms` deadline; transient errors open a shared circuit
breaker after `--tdengine-failure-threshold` failures with exponential backoff
(`--tdengine-retry-ms`..`--tdengine-retry-max-ms`), so an overloaded store is not hammered by every
symbol each second. While the breaker is open trades keep landing in the local spool; rows evicted
from the bounded in-memory queue are recorded as rewind windows and re-derived exactly from the
spool once the store recovers. On startup the writer reconciles `bar_state.first_ts`
with the oldest stored `1s` bar, so a legacy checkpoint seeded from a later observed trade cannot
make pre-restart history look pre-listing. The retention probe reads
`information_schema.ins_databases.keep` with the reserved column backtick-quoted. Run
`./scripts/check-30m-rollup.py` (with `TERMINAL_URL`/`SYMBOL` overrides) to compare the live 30m
klines against the rollup of their traded 5m children.
Explicit gap repair is `POST /history/repair` on the writable history instance. It accepts
`{symbol, from_us, to_us, actor, reason, source, path?, confirm, complete}` where `source` is
`spool` (the retained local spool) or `file` (a JSONL `HistoryTrade` file under the spool
directory, path-checked without traversal). `confirm` and `complete` must both be true. The
request is refused with `400`/`409` unless it covers one or more durable open gaps exactly (a
partial overlap is rejected), the supplied input contains trades inside those gaps, and this
process still holds the symbol Lease and its durable writer fence. Only the exact gap keys are
closed; derived `1s`/`1m`/`5m` rows are sealed with `source=archive`, changed existing rows get a
`bar_revisions` row (`source=repair`), the closing `bar_gaps` detail carries the repair id/actor/
hash, and `bar_imports` records the audit row (`repair-applied` on success or
`repair-input-rejected`/`repair-rejected`/`repair-fence-*` on rejected attempts). A missing or
empty window is rejected and the gaps stay open, so readiness remains fail-closed until
authoritative input exists. In the OrbStack lab the 2026-12-22 input-loss gaps remain open because
spool day `20809` was pruned; a missing-input repair attempt returned `409` and recorded
`repair-input-rejected`, and history `/ready` stays `503` with four `input_incomplete` symbols
until authoritative trade input is supplied.

With history on, the service derives klines from trades instead of the engine's
partial `Bar` frames, seeds the WebSocket subscribe replay from the stored rows
and publishes the same unchanged `kline` payloads. A writable history service is
rendered as one replica with `Recreate` and an HPA capped at one; the writer
allocates a monotonic `bar_state.fence`, verifies it at startup and on every add
or lease-recovery/uncertainty path, and keeps the fenced pre/post checks there.
Once its Lease is healthy and the durable fence is verified, steady-state bar
upserts take the owned fast path without two fence SELECTs per write. Lease
renewal failure, timeout or holder loss immediately marks all symbols for a
durable fence recheck before their next write, so a stale writer is still fenced
out. The live writer and REST tail share a per-symbol merge lock across "read
existing rows, upsert missing", so REST cannot overwrite a concurrently arrived
live row. The REST tail follows Binance
`/api/v3/klines` pagination and reports an incomplete page-cap result with the
first unprocessed window; spool replay streams day files and repairs a torn
tail on open. `/bars` and `/klines` clamp explicit start/end ranges to the
requested bar page before querying TDengine, so a wide seconds- or
microsecond-based range cannot materialize the full retained history.

`GET /klines?symbol=eurusd&interval=1s&startTime=...&limit=500` returns
Binance-shaped dense arrays straight from TDengine; empty windows carry the
previous close forward. `1s`/`1m`/`5m` are read from their tables, `3m` is a
read-time rollup of `1m`, and `15m`/`30m`/`1h`…`3d` prefer `5m` children with a `1m` fallback. `1w`/`1M` and non-UTC `timeZone` are
phase P5 and return `400` rather than a wrong window. Responses carry
`X-Bar-Schema: 1` and `X-Bar-Sealed-Through`.

Perpetual mark/index history shares the database but not the trade spool:
`price_ticks` stores one healthy observation per second (`ts`, `mark`, `idx`,
tag `symbol`), and `GET /fapi/v1/indexPriceKlines` (Binance `pair`) /
`/fapi/v1/markPriceKlines` (Binance `symbol`) aggregate it at read time in the Binance kline shape
(`volume` fields are `"0"`, `trades` is the observation count). Rows are sparse: a missing window
means no observation, not a flat price. `GET /fapi/v1/premiumIndex?symbol=...` returns the latest
mark/index/funding observation from the live cache. All three are additive; a
database without `price_ticks` keeps serving trade bars and returns `503` for
mark history.

```bash
cargo run -- --addr 127.0.0.1:24700 \
  --symbol eurusd:0:EUR:USD --market-data-log /tmp/eurusd.jsonl \
  --history --tdengine-url http://127.0.0.1:6041 --tdengine-database market_bars
```

`TDENGINE_URL` must point at `taosAdapter` (6041), not the native 6030 port.
`tests/history.rs` runs end to end when `TDENGINE_URL` is set and otherwise
skips; it creates and drops its own database. `TDENGINE_HA_URL` additionally runs
the three-dnode `REPLICA 3`/`VGROUPS 3` placement check, and `TDENGINE_TZ_URL`
runs the UTC `INTERVAL(24h)` check against a non-UTC server. The standard suite
also shortens a `KEEP 3650` database to 30 days and checks the `410`/pre-listing
behavior, and it creates a one-day `KEEP` database: the schema writer scales
TDengine `DURATION` down so the `KEEP >= 3 * DURATION` rule still holds.

The OrbStack lab runs a single dnode from
`k8s_control_plane/deploy/tdengine.yaml` (localhost FQDN, 8 Gi `local-path` PVC).
`taosadapter` serves REST/WebSocket on 6041 directly (the image's dual-stack
listener accepts both IPv4 ClusterIP traffic and localhost IPv6 clients); no
bridge sidecar is needed. `k8s_control_plane/deploy/tdengine-ha.yaml` is the
three-dnode profile: it sets `TAOS_FQDN`/`TAOS_FIRST_EP` for each dnode,
publishes unready headless endpoints so the cluster can form, and uses a
bootstrap Job to create the three mnodes. The image entrypoint must run as root
because it prepares `/etc/hosts` and `/etc/timezone`; capabilities are dropped.
The global
market-data service is built from `docker/k8s-history.Dockerfile`
(`matchengine-marketdata:history-arm64-v31`) and receives `--history` plus the
DSN from `MarketDataService.spec.history`; the options-cell discovery service uses
`history-arm64-v32` for its dynamic history. The terminal image
(`matchengine-trading-terminal:arm64-v66`) seeds its chart through the same-origin
`/md/klines` proxy.

The terminal view backed by this store (500 seeded `1m` bars, `HISTORY 500` in
the chart header):

![Trading terminal chart seeded from TDengine](../docs/trading-terminal-history.png)

## ⚙️ Configuration

| Flag | Default | Meaning |
|---|---|---|
| `--addr` | `127.0.0.1:24700` | HTTP/WebSocket listener |
| `--market-data-log` | unset | JSONL feed (fallback transport); repeat per symbol |
| `--archive-dir` | unset | record consumed messages to `<dir>/<symbol>.jsonl` |
| `--replay-dir` | unset | replay `<dir>/<symbol>.jsonl`; excludes live sources |
| `--nats-url` | unset | NATS server URL for the direct Profile N source |
| `--nats-subject-prefix` | unset | NATS prefix per symbol; repeat once per `--symbol` |
| `--nats-stream-base` | `2001` | first NATS stream id per symbol; repeat once per `--symbol` |
| `--mark-nats` | unset | mark source `symbol:instrument:subject`; repeatable (primary) |
| `--mark-nats-url` | `--nats-url` | NATS URL for mark sources |
| `--mark-url` | unset | mark source `symbol:instrument:base-url`; repeatable HTTP fallback |
| `--mark-poll-ms` | `1000` | mark fallback poll and stale-watchdog cadence |
| `--aeron-channel` | unset | Aeron feed (requires `--features aeron`); repeat per symbol |
| `--aeron-stream-base` | `2001` | first stream id per symbol; repeat once per `--symbol` |
| `--aeron-dir` | `AERON_DIR` | media-driver directory; repeat per symbol |
| `--aeron-embedded-driver` | off | embed one driver per symbol (demos/tests) |
| `--symbol` | required | `name:id:base:quote`, repeatable (e.g. `eurusd:0:EUR:USD`) |
| `--bar-intervals-ms` | `1000,60000` | kline intervals (match the engines); `/info` advertises this configured list, and wider intervals such as `300000,900000,3600000` are accepted when enabled on both the engine and service |
| `--all-market-interval-ms` | `1000` | cadence of the `!miniTicker@arr` / `!ticker@arr` aggregate arrays (`0` disables publication) |
| `--max-connections` | `256` | per instance |
| `--max-streams` | `1024` | terminal multi-symbol connection (Binance parity) |
| `--fast-max-streams` | `32` | fast single-symbol connection |
| `--fast-only` | off | disable `/ws` and `/stream`; serve only `/ws/<symbol>@<stream>` |
| `--terminal-conflation-ms` | `100` | terminal conflation for latest-value streams; `0` disables |
| `--terminal-max-frames-per-second` | `2000` | per-connection budget for conflatable terminal frames; held values flush at refill; `0` disables |
| `--queue` | `1024` | per-connection sequenced queue |
| `--ping-secs` / `--pong-timeout-secs` | `180` / `600` | connection hygiene |
| `--connection-lifetime-secs` | `86400` | forced reconnect |
| `--heartbeat-timeout-secs` | `30` | mark a symbol not ready when no frame/heartbeat arrives within this window |
| `--snapshot-levels` | `200` | subscribe-time depth levels |
| `--extensions` | off | expose the engine extension streams (`@sweep`, `@status`, `@lifecycle`); off keeps the public catalogue Binance-only |
| `--no-lifecycle` | off | hide the extension `@lifecycle` stream even with `--extensions` |
| `--history` | off | enable the TDengine bar writer and `GET /klines` |
| `--tdengine-url` | `http://127.0.0.1:6041` | `taosAdapter` endpoint (`TDENGINE_URL`) |
| `--tdengine-user` / `--tdengine-password` | `root` / `taosdata` | credentials (`TDENGINE_USER` / `TDENGINE_PASSWORD`) |
| `--tdengine-database` | `market_bars` | database (`TDENGINE_DATABASE`) |
| `--tdengine-auto-create` | `true` | create database/stables on start; `false` verifies an operator-managed schema |
| `--tdengine-vgroups` / `--tdengine-replica` | `1` / `1` | database layout; use `3` replicas in production |
| `--tdengine-keep-days` | `3650` | `KEEP` for the bar database |
| `--tdengine-batch-rows` | `2000` | rows per subtable upsert statement |
| `--history-seal-lag-ms` | `2000` | event-time lag before a closed window is sealed |
| `--history-flush-delay-ms` | `2000` | maximum wait before batching pending `1s` rows into one upsert (`0` flushes every tick) |
| `--history-checkpoint-interval-ms` | `5000` | routine `bar_state` checkpoint cadence (`0` writes every tick); structural/gap/lease changes still write immediately |
| `--history-snapshot-bars` | `500` | WS subscribe-time bar replay depth |

Engine-side Aeron flags (feature `market-data-aeron`):

| Flag | Default | Meaning |
|---|---|---|
| `--market-data-aeron-channel` | unset | enables `AeronSink` on this channel |
| `--market-data-aeron-stream-base` | `2001` | feed base; snapshot requests use base + 9 |
| `--market-data-aeron-snapshot-every-ms` | `30000` | periodic reset depth snapshot; `0` disables |
| `--market-data-aeron-heartbeat-ms` | `1000` | idle STATUS heartbeat; `0` disables |

## 📈 Scale-out

Instances are homogeneous and stateless: each subscribes to the same Aeron
streams and serves the complete catalogue. Add instances behind a load balancer
(any instance can serve any client); the marginal client cost is one queue and
socket writes, while upstream ingestion is constant per instance. State is
rebuilt from the periodic snapshot + deltas, so restart and replacement need no
engine involvement. A slow instance is isolated by Aeron flow control; a slow
client is isolated by its own queue.

With dynamic discovery, a new contract engine is added to every instance without
a pod restart; the history writer is still elected per symbol by the existing
Lease. The chain/BFF remains the authority for which contracts are listed; the
market-data service only serves the streams and history for the registrations it
accepts.

## 🧪 Tests

```shell
cargo test --manifest-path market_data_system/Cargo.toml
cargo test --manifest-path market_data_system/Cargo.toml --features aeron
cargo clippy --manifest-path market_data_system/Cargo.toml --all-targets -- -D warnings
```

The default suite covers stream parsing, kline intervals, payloads, WebSocket
snapshots/conflation/combined streams, control errors, two-symbol tests, and
archive record-then-replay:
one holds both symbols on a single connection, the other switches
`UNSUBSCRIBE`/`SUBSCRIBE` and verifies `LIST_SUBSCRIPTIONS` and the
per-connection metrics; `tests/archive.rs` records a channel source and re-reads
the same messages through `jsonl_source`. The terminal final-value regressions
(`terminal_conflates_latest_value_streams_but_fast_does_not`,
`terminal_frame_budget_flushes_the_newest_pending_value`) prove a held BBO is
flushed after a quiet conflation window or budget refill,
`terminal_budget_flushes_pending_streams_without_starvation` checks two streams
sharing a one-frame budget, `terminal_unsubscribe_releases_a_held_value_before_the_ack`
checks removal ordering and queue-byte release,
`terminal_trade_subscribe_replays_the_last_fifty_trades_oldest_first` covers the
tape replay and `fast_trade_subscribe_stays_live_only` the fast-profile
exception, and `concurrent_subscribes_keep_the_depth_boundary_during_feed_updates`
checks the snapshot/diff boundary while the feed is moving. The history suite
also asserts that `/klines` reuses and coalesces catalog probes, that a cold KEEP
probe is single-flight, and that a warm source cache cannot hide a newly written
bar. The `aeron` feature adds an
embedded driver test that publishes engine wire frames over IPC and asserts they
reach the WebSocket client, a fragmented-snapshot reassembly regression, two
single-node subscribers receiving identical frames under load, and a stream-2010
request round-trip; `tests/transport_fanout.rs` checks real NATS/Aeron
ingestion share the same fan-out shape under load. The engine has
matching `market_data::aeron` tests for publish/receive, the idle heartbeat and
the stream-2010 subscription behind `--features market-data-aeron,aeron-precompiled`.
`cargo bench --manifest-path market_data_system/Cargo.toml --bench ws_fanout`
reports WebSocket fan-out (see [`docs/PERFORMANCE.md`](../docs/PERFORMANCE.md#websocket-fan-out-2026-11-10)).

> **Dependency pin:** rusteron is pinned to `0.2.13`. Versions from `0.2.14`
> call `std::hint::cold_path`, which is not available on the project's stable
> toolchain. The feature uses `static` + `precompile-rustls`, so the first build
> downloads precompiled Aeron C libraries (no cmake/Java needed). On Linux the
> static link also needs `libbsd-dev` and `uuid-dev`; CI installs them.
