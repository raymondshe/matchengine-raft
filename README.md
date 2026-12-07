```
███╗   ███╗ █████╗ ████████╗ ██████╗██╗  ██╗███████╗███╗   ██╗ ██████╗ ██╗███╗   ██╗███████╗    ██████╗  █████╗ ███████╗████████╗
████╗ ████║██╔══██╗╚══██╔══╝██╔════╝██║  ██║██╔════╝████╗  ██║██╔════╝ ██║████╗  ██║██╔════╝    ██╔══██╗██╔══██╗██╔════╝╚══██╔══╝
██╔████╔██║███████║   ██║   ██║     ███████║█████╗  ██╔██╗ ██║██║  ███╗██║██╔██╗ ██║█████╗      ██████╔╝███████║█████╗     ██║
██║╚██╔╝██║██╔══██║   ██║   ██║     ██╔══██║██╔══╝  ██║╚██╗██║██║   ██║██║██║╚██╗██║██╔══╝      ██╔══██╗██╔══██║██╔══╝     ██║
██║ ╚═╝ ██║██║  ██║   ██║   ╚██████╗██║  ██║███████╗██║ ╚████║╚██████╔╝██║██║ ╚████║███████╗    ██║  ██║██║  ██║██║        ██║
╚═╝     ╚═╝╚═╝  ╚═╝   ╚═╝    ╚═════╝╚═╝  ╚═╝╚══════╝╚═╝  ╚═══╝ ╚═════╝ ╚═╝╚═╝  ╚═══╝╚══════╝    ╚═╝  ╚═╝╚═╝  ╚═╝╚═╝        ╚═╝
```

# ⚡ Matchengine Raft

<p align="center">
  <img src="./match_engine/MatchEngineRaft.png" alt="Matchengine Raft logo" width="380">
</p>

[![CI](https://github.com/raymondshe/matchengine-raft/actions/workflows/ci.yml/badge.svg)](https://github.com/raymondshe/matchengine-raft/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/rust-%E2%89%A5%201.89-orange.svg)](https://www.rust-lang.org)
[![License: MIT](https://img.shields.io/badge/license-MIT-green.svg)](./LICENSE)
[![Snapshot v11](https://img.shields.io/badge/snapshot-v11-blue.svg)](./docs)
[![Market-data wire v7](https://img.shields.io/badge/marketdata%20wire-v7-blue.svg)](./docs/MARKET_DATA_PLAN.md)
[![Ledger wire v6](https://img.shields.io/badge/ledger%20wire-v6-blue.svg)](./ledger/README.md)
[![WAL fsync: configurable](https://img.shields.io/badge/WAL%20fsync-configurable-blue.svg)](./docs/STORAGE.md)

**A complete exchange stack you can inspect, replay and operate — end to end.**

At its core is a Raft-replicated matching engine in Rust: deterministic order execution with
18-decimal precision, a full order-type lifecycle, replicated match events, and WAL durability you
tune to the deployment rather than inherit by assumption. Every state change is observable — replay
the log, dump a snapshot, reproduce a fill, or watch the book live in the operational console.

Around that core sits the rest of the exchange. A deterministic market-data path carries trades over
Aeron multicast or NATS into a Binance-style WebSocket service, backed by exact historical bars in
TDengine, per-symbol writer leases, and REST tail repair that closes real gaps instead of hiding
them. A stateless order-system BFF powers a React trading terminal while the book stays
market-data-fed and clients never poll the engine. A separate in-memory asset ledger, replicated by
its own Raft group, owns balances, freezes and settlement postings without putting a database
transaction on the order path. The next product layer — a separate perpetual ledger with its own
Raft group, plus dual-ledger routing in the BFF — is already partially landed and is the top build
priority.

Operations are part of the design, not an afterthought. A CRD-driven Kubernetes control plane elects
an operator, bootstraps Raft, rolls pods one at a time with wire and snapshot compatibility gates,
verifies backups by restoring and hashing them, and exposes metrics, logs, alerts and dashboards.
The result is a system that runs in a single-node lab and scales into a sharded fleet — with no
black boxes, no hidden state and no guessing about what the engine did.

**On this page:** [why this stack](#-why-teams-pick-it) · [repository map](#-seven-components-one-stack) ·
[architecture](#-architecture) · [quick start](#-quick-start) · [capabilities](#-features) ·
[perpetual](#-next-priority-perpetual-markets) · [market data and bars](#-historical-bars-with-tdengine) ·
[terminal](#-trading-terminal) · [Kubernetes](#-kubernetes-control-plane) ·
[security](#-security-and-deployment-boundary) ·
[performance](#-performance) · [observability](#-observability-ui) · [docs](#-documentation-and-testing).

## ✨ Why teams pick it

| Layer | What you get | Dive in |
|---|---|---|
| ⚡ **Matching** | Deterministic price-time book, full order-type lifecycle, STP and exact 18-decimal arithmetic — `apply` never reads a clock, so replaying the log reproduces the book. | [Features](#-features) · [Matching](./docs/MATCHING.md) |
| 🛡️ **Durability and consensus** | OpenRaft 0.10 over gRPC with Pre-Vote and leadership transfer, a segmented checksummed WAL with selectable fsync, atomic snapshots and snapshot + WAL-tail recovery. | [Storage](./docs/STORAGE.md) · [API](./docs/API.md) |
| 📡 **Market data** | A bounded, leader-gated trade feed over Aeron or NATS, Binance-style WebSocket streams with conflation, and exact TDengine historical bars with Lease-guarded writers and REST gap repair. | [Historical bars](#-historical-bars-with-tdengine) · [Market-data system](./market_data_system/README.md) |
| 🧾 **Clients and APIs** | Leader-aware Rust client, `/events` cursors, batch writes, local-lease reads with `ReadIndex` fallback, and per-node write admission. | [API](./docs/API.md) · [Match results](./docs/MATCH_RESULTS.md) |
| 🖥️ **Trading surface** | A stateless order-system BFF and a pure React/TS terminal for spot and isolated perpetuals — the book is market-data-fed and the browser never calls engine `/write`. | [Terminal](#-trading-terminal) · [Order desk](./order_system/README.md) |
| 🧾 **Assets** | A Raft-replicated, in-memory double-entry ledger with holds, a claim/lease dispatcher as the sole engine writer, coalesced `Submit` batching (one Raft entry per queued batch) and exact postcard wire format — the database is designed as an async projection, not the order-path authority. | [Ledger](#-asset-ledger) · [Design](./docs/IN_MEMORY_ASSET_MANAGEMENT.md) |
| 🚧 **Perpetual** | **The next build priority.** A separate perp ledger, BFF target routing and the dispatcher→engine→ingestor→position path are in place; the #46b collateral bridge, #46d margin/risk core, #46e leases/coalescing/amend, mark-based TP/SL decisions and the D21 sequence→cell router are landed. The V1 MVP (wallet bridge, demo desk and positions) is runnable; the live mark-trigger worker, funding/liquidation/ADL with the engine-order ADL/backstop auction, the full risk UI, the PerpLedgerService CRD, the 100k drill and the latency SLO are landed. Cross-margin/dynamic curves, user-range routing and deeper HA/scale remain. | [Perp ledger](./perp_ledger/README.md) · [Design](./docs/PERPETUAL_DESIGN.md) |
| ☸️ **Operations** | Embedded console, probes, metrics, replay tools, CRD-driven fleet control, one-pod-at-a-time rolls, verified backups and a ready observability stack. | [Kubernetes](#-kubernetes-control-plane) · [Observability](#-observability-ui) |

## 🚧 Next priority: perpetual markets

The spot stack is implemented and exercised end to end. **The next priority is the perpetual layer.**

[![Perpetual architecture with HA design highlighted](docs/perp-ha.png)](docs/perp-ha.html)

*Interactive [architecture diagram](docs/perp-ha.html) — HA modes are shown on each component.*

**V1 MVP:** one command runs the spot ledger, perp ledger, engine, dispatcher,
ingestor, collateral bridge and demo desk together:

```sh
./scripts/demo-perp-mvp.sh          # perp-only, http://127.0.0.1:24500/demo/
MVP_SMOKE=1 ./scripts/demo-perp-mvp.sh   # perp self-test and exit

# Full spot + perp, single-node bare metal (no OrbStack/Kubernetes):
./scripts/demo-local-mvp.sh          # http://127.0.0.1:24900/demo/
./scripts/demo-local-mvp.sh --smoke  # spot+perp self-test and exit
```

See [`docs/RUNBOOK.md`](docs/RUNBOOK.md#bare-metal-single-node-demo-no-orbstack) for the
single-node ports, resource profile and walkthrough, and
[`docs/PERPETUAL_MVP.md`](docs/PERPETUAL_MVP.md) for the perp-only flow.

The foundation is already checked in:

- `perp_ledger/` — a separate OpenRaft group with its own wire/snapshot v8, USDT collateral,
  perp order intents/outbox, ordered engine-event apply, mark checkpoints, the replicated bridge
  transfer table and gRPC API. The #46d position/margin core tracks isolated margin, PnL,
  liquidation prices, a per-instrument risk index, bounded funding sweeps and open interest; #46e
  adds mark-based TP/SL decisions and the D21 sequence→cell router; #46b adds the
  spot escrow/collateral bridge with a reconciliation gate.
- `perp-bridge` — moves USDT between the spot escrow account and perp collateral with idempotent,
  crash-resumable legs. It stores `spot_escrow` vs perp liability and pauses new risk with
  `bridge_not_backed` when the escrow is short; pending/failed/stuck transfers are observable.
- `perp-dispatcher` / `perp-ingestor` — the sole engine writer and the ordered fill ingestor; the
  dispatcher uses replicated outbox leases and per-target engine batches, and one ingestor process
  can cover many targets. A place→fill→position pipeline runs end to end, including 1,000-target
  claim/bind/cursor evidence.
- `order_system/` — one BFF process carries spot and perpetual targets; perp targets reserve
  margin through `PlacePerpIntent`, return a durable pending intent, and expose the perp account,
  positions and mark in `/demo/api/state`.
- `k8s_control_plane/` — `OrderSystemTarget` renders `perpLedgerAddr`/`perpInstrument`/`perpTarget`
  and validates `requireLedger` per product.

Still to build, in priority order:

1. live index/mark service and the mark-trigger worker that pages TP/SL decisions;
2. funding schedule and liquidation/insurance/ADL execution;
3. full perp PnL/funding/risk UI, conditional-order entry, public risk streams and the
   `PerpLedgerService` CRD;
4. the portfolio-margin decision (D19) and scale/compliance evidence.

See [`docs/PERPETUAL_DESIGN.md`](./docs/PERPETUAL_DESIGN.md),
[`docs/PERPETUAL_SCALE_AUDIT.md`](./docs/PERPETUAL_SCALE_AUDIT.md) and
[`docs/PERPETUAL_INDUSTRY_NOTES.md`](./docs/PERPETUAL_INDUSTRY_NOTES.md).

## 🧩 Seven components, one stack

| Project | What it is | Start here |
|---|---|---|
| 🦀 **match_engine** | Raft-replicated, deterministic matching engine: order book, WAL/snapshots, gRPC Raft, event log, market-data feed and operational console | [`match_engine/README.md`](./match_engine/README.md) |
| ☸️ **k8s_control_plane** | CRD-backed manager, Lease-elected operator, renderer and GUI for single-symbol engine fleets | [`k8s_control_plane/README.md`](./k8s_control_plane/README.md) |
| 📡 **market_data_system** | Standalone Aeron/NATS/JSONL consumer serving Binance-style WebSocket market data and TDengine-backed historical bars | [`market_data_system/README.md`](./market_data_system/README.md) |
| 🧾 **order_system** | Stateless order-entry BFF/WebUI with gRPC engine, spot-ledger and perp-ledger clients; one process serves spot and perpetual targets | [`order_system/README.md`](./order_system/README.md) |
| 🧾 **ledger** | Raft-replicated in-memory asset ledger: double-entry accounts, holds/freezes, coalesced gRPC submits, a claim/lease outbox dispatcher, snapshots and a node binary | [`ledger/README.md`](./ledger/README.md) |
| 🧾 **perp_ledger** | Separate Raft perpetual ledger: instruments, USDT collateral, perp intents/outbox, `perp-dispatcher`, `perp-ingestor`, fill→position apply, mark checkpoints and snapshots | [`perp_ledger/README.md`](./perp_ledger/README.md) |
| 🖥️ **trading_terminal** | Pure React/TS Binance-style spot/perpetual terminal: book, tape, chart, order ticket, wallet bridge and positions behind nginx | [`trading_terminal/README.md`](./trading_terminal/README.md) |

```text
.
├── match_engine/          # engine crate, benches, examples, tests, fuzz, console assets and Dockerfiles
├── k8s_control_plane/     # manager API/GUI, operator and CRDs
├── market_data_system/    # WebSocket market-data service + historical bar writer/query
├── order_system/          # demo order desk and BFF
├── ledger/                # Raft-replicated in-memory asset ledger (OpenRaft 0.10)
├── perp_ledger/           # separate Raft perpetual ledger (wire/snapshot v8, margin/risk/ADL-auction, TP/SL, D21, bridge)
├── trading_terminal/      # React/TS terminal + nginx proxy (no Rust, own build)
├── docs/                  # cross-project design, API, runbook, diagrams and performance notes
├── scripts/               # cluster, lab and demo orchestration
└── .github/workflows/     # CI, fuzz and benchmark workflows
```

## 🏗️ Architecture

This project extends the
[example-raft-kv](https://github.com/datafuselabs/openraft/tree/main/example-raft-kv) with
persistent storage, a gRPC transport and a live market-data path. The overall architecture is
shown first: order entry is ledger-only, the outbox dispatcher is the sole engine writer, and the
ledger and each symbol engine run their own Raft group. The runtime deployment view follows, with
the three-voter engine cluster, the order-desk tier shared by user ID, and the market-data fan-out.
For an interactive, source-linked view of the overall system, open the
[interactive architecture diagram](./docs/matchengine-raft-architecture.html); the
[interactive runtime diagram](./docs/matchengine-raft-runtime.html) covers the deployment topology.

<p align="center"><strong>Overall architecture</strong></p>

<p align="center">
  <a href="./docs/matchengine-raft-architecture.html"><img src="./docs/matchengine-raft-architecture.png" alt="matchengine-raft overall architecture: ledger-only order entry, ledger and symbol Raft groups, and the market-data plane" width="1000"></a>
</p>

<p align="center"><em>Ledger-only order entry, the ledger and symbol-engine Raft groups, the outbox dispatcher as the sole engine writer, and the market-data/history plane.</em></p>

<p align="center"><strong>Runtime architecture</strong></p>

<p align="center">
  <a href="./docs/matchengine-raft-runtime.html"><img src="./docs/matchengine-raft-runtime.png" alt="Three-voter match engine runtime with order-desk and market-data tiers" width="1000"></a>
</p>

<p align="center"><em>Three-voter engine cluster (quorum 2/3), order-desk tier shared by user ID, and the leader-gated Aeron feed fanned out to stateless market-data instances.</em></p>

Peer-to-peer Raft RPCs, the trusted-service `MatchEngineApi`, and the `EventService` stream use gRPC
on `port + 1000`. The public application and management JSON API stays on the `--http-addr`
listener. The order-system BFF and clearing workers use the gRPC API; `MATCHENGINE_HTTP_WRITES=0`
disables the JSON order-write routes once clients have migrated.

**Runtime notes.** `RAFT_CORE_WORKERS` moves RaftCore and the state-machine worker onto a dedicated
runtime; leader-consistent reads default to `local_lease` with a `ReadIndex` fallback while `/read`
stays local; and market-data egress uses a bounded `try_send` off the consensus path, so a slow
subscriber never blocks `apply`. On the order path, the BFF commits a `PlaceIntent` and returns
`202` as soon as the reservation is durable; the ledger API coalesces concurrent `Submit`s into one
Raft `Batch` entry, and the outbox dispatcher (replicated claim/lease) is the only engine writer.
Details live in [Capabilities](#-features) and [Storage](./docs/STORAGE.md).

## 🧪 Features

✅ Everything below is implemented in this repository and exercised by tests.

**🧩 Matching engine**
- **Price-time priority order book** with GTC, IOC, FOK, GTD, Day, market, market-to-limit, post-only, iceberg, stop-market, stop-limit, trailing-stop and pegged orders, plus self-trade prevention.
- **Amend and cancel** with deterministic priority rules: same-price reductions keep time priority; price or size increases re-queue under a new sequence.
- **Asset-aware fee deduction** with maker/taker rates, rebates and exact notional accounting; crypto/FX default to received-asset fees, ETF/equity always settle in quote.
- **Base or quote volume** with tick/lot enforcement, quote-limit normalization and quote-budget market sweeps.
- **Exact 18-decimal fixed point** from API input through matching, events, snapshots and the market-data feed — no `f64` arithmetic in the matching path.

**🛡️ Durability and recovery**
- **Raft-replicated state machine** with durable membership and application state; WAL fsync is configurable.
- **Segmented, checksummed WAL** with `RAFT_WAL_FSYNC_MS`: unset = no fsync (default; requires at least 4 voters), `0` = every append, `N > 0` = periodic every N ms; torn-tail recovery. `--max-wal-append-bytes` (default 8 MiB) splits one apply batch into byte-bounded writes under one disk lock and one fsync.
- **Prototype async WAL** (feature-gated, off by default): `append` defers fsync to a Tokio worker and fires `IOFlushed` only when durable; includes pending-entry reads and crash-recovery tests. Build with `--features async-wal`; run with `--async-wal` and `RAFT_WAL_FSYNC_MS=0`.
- **Four-voter no-fsync floor**: `/init` and `/change-membership` reject fewer than four voters, and writes return `503` until four voters exist, so a committed entry stays on at least three nodes. The OrbStack lab runs three-voter groups with `RAFT_WAL_FSYNC_MS=0` (fsync every append) to save resources; the floor applies only when fsync is unset. Manual commands and sizing: [`docs/VOTER_SIZING.md`](./docs/VOTER_SIZING.md).
- **Atomic snapshots** written by temp file → fsync → rename → directory fsync, with checksum validation before install. Cached snapshot bytes are shared as `Arc<[u8]>`, and a received snapshot streams into a validated staging file instead of an unbounded memory buffer.
- **Snapshot policy for real workloads**: every 100,000 applied entries or 30 minutes when newer entries exist, configurable with `--snapshot-interval-ms`.
- **Snapshot + WAL-tail recovery** that restores the latest snapshot, event window and idempotency map, then replays only newer log entries.
- **gRPC replication** with bidirectional `stream_append`, chunked snapshot transfer, Pre-Vote elections, leadership transfer and independent per-peer channels.
- **Trusted-service gRPC application API** for `Write`, `Read`, `Events`, `EventsStatus` and `NodeStatus`; the order system and clearing workers use it instead of the JSON write/read routes, and `MATCHENGINE_HTTP_WRITES=0` closes the HTTP order-write path.

**🔌 APIs and data feeds**
- **Durable match-event feed** at `POST /events` with cursor pagination, long-poll (`wait_ms`), retention limits, `client_order_id` idempotency, gRPC `StreamEvents` streaming and a reference MQ bridge sidecar; replay-safe retries.
- **Deterministic market-data feed** with leader gating, shadow book, BBO, depth snapshots/deltas, lifecycle events, OHLC bars and a compact binary wire format with a reference decoder. The feature-gated **Aeron** egress publishes it on streams 2001–2007 with one exclusive publication per stream, an idle STATUS heartbeat and a stream-2010 snapshot-request path.
- **Standalone market-data system** at [`market_data_system/`](./market_data_system/): consumes the feed over Aeron or JSONL and serves Binance-style WebSocket streams. One instance serves several symbols from a shared hub; clients hold a per-connection subscription set, switch symbols with live `UNSUBSCRIBE`/`SUBSCRIBE`, and scale horizontally without adding engine work. Late joiners request an immediate snapshot from the engine; `/ready` also expires on a missing frame/heartbeat.
- **Flexible read consistency**: local `/read`, linearizable leader reads and follower reads. Leader-consistent paths use OpenRaft's caller-side lease cache (`local_lease`) by default, then the core lease path, then `ReadIndex` when the lease is stale; `--read-policy read_index` forces a fresh quorum round and `lease` keeps the core path. The four-node benchmark measured 11–36% higher read throughput and ~40% lower 64-reader p50/p99 than the core lease path. Lease reads require bounded clock drift (NTP/PTP); `/read-policy/status` reports hits and fallbacks.
- **Leader-aware clients**: the order desk's gRPC client follows `leader-id`/`leader-addr` metadata; the `MatchEngineClient` HTTP client remains for compatibility and tests. Retries are at-least-once, so use `client_order_id` for idempotent write retries.
- **Operational APIs** for initialization, membership changes, metrics, event status and market-data status.
- **Batch writes** at `POST /write_batch`: multiple requests in one Raft entry and one WAL append, with per-request sequences and continuous event ordinals.
- **P99-aware write admission**: each node caps concurrent JSON and gRPC writes at 1,024 by default, returns `429`/`RESOURCE_EXHAUSTED` on overflow, and exposes current/peak/admitted/rejected counters at `/admission/status`.

**🧾 Asset ledger**
- **Double-entry, in-memory state** for deposits, withdrawals, reserves, releases, transfers and order intents; user available/held buckets can never go negative and each asset sums to zero.
- **Order intents and an in-ledger outbox**: `PlaceIntent` reserves, creates the intent and appends the submit record in one Raft entry; cancel/amend, bind/reject/expire and fill settlement follow, with scoped idempotency keys and event-id dedupe.
- **Coalesced placement (wire 6)**: the API's `Submit` handler enqueues into a bounded channel and a writer drains up to 128 already-queued commands into each `LedgerCommand::Batch` entry, then up to eight entries into one `client_write_many` call, so one WAL append/fsync covers a placement burst in FIFO order. `SubmitBatch` sends 1..=128 commands as one RPC and one entry with per-command responses; the BFF's batch place/cancel routes use it. Apply recurses so every sub-command keeps its own sequence and response; no caller sees the wrapper.
- **Claim/lease dispatcher**: the outbox dispatcher is the sole engine writer and claims pages through a replicated lease, so replicas share recovery work across a leader change. A stale record is quarantined only after a prior claim, so a burst that pushes the queue past the safe window does not destroy healthy intents.
- **Engine ingestion and batch settlement**: a gRPC/HTTP ingestor reads engine events in log order, stores the durable cursor in the same Raft entry as the postings, blocks on unknown sequences or overflowed fields, and settles pages atomically; clearing can submit `SettleBatch` instead.
- **OpenRaft 0.10 replication** with direct reuse of the engine's segmented `LogStore`, persistent state-machine snapshots (v6 with replicated leases), a three-voter leader-kill test and followers-first rolling upgrades.
- **Binary internal API**: gRPC `Submit`/`GetAccount`/`GetOrder`/`GetOrderBySequence`/`GetCursor`/`PendingOutbox` with versioned postcard payloads, fixed-width IDs and compact error codes; no JSON on the internal command path.
- **Performance evidence**: 8,010 durable `PlaceIntent`s/s at C=64 and 16,258/s at C=256 with every-append fsync, plus 6,752 BFF placements/s at C=128 (8,907/s with two BFF replicas); a `Reserve` command still encodes to 33 B and decodes in ~16.5 ns locally, versus 98 B / ~243 ns for JSON. See [Performance](#-performance) and `cargo bench --bench wire`.
- **Operable by default**: `/health`, `/ready`, `/metrics` and an embedded console on `--status-addr`; readiness is a known leader plus an applied state machine (not an exact apply barrier), and a 10-minute startup probe covers a slow WAL replay on restart.
- **Runnable node**: `cargo run --manifest-path ledger/Cargo.toml --bin ledger -- --id 1 --init ...`.

**📊 Operational visibility**
- **Embedded WebUI console** at `/console/`: cluster health, Raft leadership and replication, storage/event/feed state, a leader-only event viewer and diagnostics — no build step or external assets. The applied `BASE/QUOTE` trading symbol is the page hero.
- **Guarded Raft actions**: graceful leadership transfer over the gRPC `TransferLeader` RPC, a best-effort Pre-Vote election request, and snapshot triggering, with confirmation, action locking and audit logs.
- **Standalone demo order desk** at [`order_system/`](./order_system/): a separate process and crate that places real orders and shows the full book, symbol configuration, a cursor-following `/events` tape and labelled demo estimates of the order-system freeze plus maker/taker fee settlement, with a demo-only linear perpetual/leverage overlay (the real perpetual/position design is [`docs/PERPETUAL_DESIGN.md`](./docs/PERPETUAL_DESIGN.md)); reuses the console theme.
- **Health and readiness probes**: `/health` reports the gRPC listener, Raft core and WAL/state-machine frontier; `/ready` additionally requires a known leader, and `/pretrade/status` reports symbol/provisioning readiness reasons, making them suitable for orchestrators and pre-trade gates.

**☸️ Kubernetes fleet control (production shape)**
- **One control plane for thousands of single-symbol engines** — each symbol keeps its own process and four-voter Raft group; a 2,000-symbol fleet is 8,000 engine processes and, at 20 processes per pod, 100 four-pod shards (400 pods), partitioned into cells. Packing cuts pods and Kubernetes objects, not the per-symbol Raft groups.
- **Zero-impact supervisor mode** — one supervisor container per pod reads `processes.json` and starts/stops individual children; adding, stopping or starting a symbol leaves every other engine's PID, listener and data directory untouched. The OrbStack validation kept all pod UIDs and restart counts unchanged while adding and cycling children.
- **Explicit containers blast-radius guard** — a non-empty containers shard returns `409 restart_required`; `allowRestart` opts into a one-voter-at-a-time pod roll, so a routine add cannot silently restart the fleet.
- **Complete lifecycle with storage decisions** — graceful shutdown/start reuses the same deployment, slot/ports and PVC and recovers WAL/snapshot without a new `/init`; an idle shard can be dropped with `retainStorage` keeping the PVCs for restore or deleting them irreversibly.
- **CRD-backed desired state** — nine `matching.io` CRDs (`TradingSymbol`, `SymbolShard`, `SymbolDeployment`, `SymbolRoute`, `Cell`, `MarketDataService`, `OrderSystem`, `LedgerService`, `TradingTerminal`) with status subresources; the manager writes through the Kubernetes API server, rebuilds its cache from informers, uses `resourceVersion` concurrency and rate-limits status writes. etcd persists the CRs; the manager never connects to etcd directly, and engine WAL/events never go there.
- **Lease-elected cell operator** — watches the CRDs, server-side-applies/prunes the StatefulSet/Services/PDB/NetworkPolicy/ConfigMap, labels the dedicated-shard leader for the leader Service, and writes shard/deployment/route/symbol status and conditions. Watches trigger immediate reconciliation; a Kubernetes Lease serializes replicas.
- **Desired-state manager, not a hand-run YAML pile** — catalog validation, lowest-free slot and `httpBasePort + slot` allocation, rendered StatefulSet/Services/PDB/NetworkPolicy/ConfigMap, reconcile bootstrap/upgrade plans, audit and an engine-console proxy across many shards and cells.
- **Production Kubernetes primitives** — four-voter shards, one PVC per pod, PDB, NetworkPolicy, headless gRPC services, health/readiness probes, non-root images and leader-aware routing metadata. The reference manager, supervisor and Lease-elected operator are implemented here; the operator also runs bootstrap/config/membership, quorum-safe containers add/start/stop rolls, PVC retention and cross-shard cutover/rollback.

See [the Kubernetes control-plane demo](./k8s_control_plane/README.md) for the runnable
implementation and [the design](./docs/KUBERNETES_CONTROL_PLANE.md) for the production operator
contract.

**✅ Built to be trusted**
- **Bounded public edge**: request-body, read-key, event-page, idempotency-key and snapshot-size limits, with malformed input rejected before Raft.
- **Explicit internal-service contract**: loopback or trusted private networks, gateway-owned TLS/authentication, plus startup warnings for non-loopback binds.
- **Fail-fast transport health**: if the gRPC listener dies, `run()` stops the node and returns an error instead of leaving a half-healthy HTTP API serving peers that cannot reach it.
- **Correctness evidence**: randomized differential tests against a reference model, explicit order-type conformance cases, deterministic replay checks and cluster recovery tests.
- **One symbol per process/cluster** for isolated resources and failure domains; scale horizontally by running one deployment per symbol.

## 🚀 Quick start

The fastest way to see the whole system is the laptop demo: one script starts the spot and
perpetual ledgers, engines, BFF, market data and terminal, and the simulators keep both books
moving.

| Goal | Start here |
|---|---|
| **⭐ Try the laptop exchange with live spot/perp books** | **[Bare-metal demo, simulators and footprint](docs/RUNBOOK.md#spot-and-perpetual-simulators)** |
| Inspect a single engine and its HTTP API | [Run the engine](#run-the-engine) below |
| Exercise replication, membership and recovery | [Start a local cluster](#start-a-local-cluster) below |
| See order entry and market data together | [Run the demos](#run-the-demos) below |
| Run the asset ledger and its Raft tests | [Asset ledger](#-asset-ledger) below |
| Operate a multi-symbol fleet | [Kubernetes control plane](#-kubernetes-control-plane) |
| Understand the design before running anything | [Architecture](#-architecture) and [Documentation](#-documentation-and-testing) |

### Run the engine

```shell
cd match_engine
cargo build --release
cargo run --release --bin matchengine-raft -- --id 1 --http-addr 127.0.0.1:21001
```

`protoc` is not required: the build script vendors it. Rust 1.89 or later is required (edition 2024).

### Start a local cluster

```shell
./scripts/test-cluster.sh
```

The script builds, starts a four-node cluster, initialises it, adds learners, changes membership
and reads the book back from every node. Use `--nodes N`, `--base-port`, `--keep`, `--no-fsync`,
`status` and `stop` to control it. See the [runbook](./docs/RUNBOOK.md) for manual startup,
membership changes, failure drills and recovery.

### Run the demos

```shell
./scripts/demo-pair.sh             # two engines + order desk
./scripts/demo-local-mvp.sh --terminal  # single-node spot+perp stack + terminal
./scripts/market-data-system.sh    # two engines + market-data WebSocket service
```

To fill the laptop stack's books without clicking, keep `demo-local-mvp.sh` running and start one
or both simulators in another terminal:

```shell
python3 scripts/spot-sim.py --bff http://127.0.0.1:24900 --target btcusdt
python3 scripts/perp-sim.py --bff http://127.0.0.1:24900 \
  --mark-url http://127.0.0.1:24980/ready
```

See [the simulator and resource-footprint guide](docs/RUNBOOK.md#spot-and-perpetual-simulators)
for the ladder, position and `ps`/`top` options.

## 🧾 Demo components

The standalone [order desk](./order_system/README.md) and
[market-data service](./market_data_system/README.md) have their own run instructions,
screenshots and design links. Start both with the scripts above.

## 🧾 Asset ledger

The matching engine is deliberately balance-agnostic. `ledger/` is the separate service that owns
balances and holds:

[![Order system, clearing and match engine — ledger integration](./docs/order-clearing-engine.png)](./docs/order-clearing-engine.html)

- **In-memory first.** A single Raft leader applies `LedgerCommand`s in order; user `available` and
  `held` buckets, deposits, withdrawals, transfers and order intents are updated without a database
  transaction on the order path.
- **Raft replicated.** OpenRaft 0.10 with a 3-voter production group (1 voter in development),
  direct reuse of the engine's segmented `LogStore`, persistent state-machine snapshots and
  snapshot install for a late learner. Three/five-voter sizing and membership:
  [`docs/VOTER_SIZING.md`](./docs/VOTER_SIZING.md).
- **Order intents and outbox.** `PlaceIntent` is one Raft entry that reserves the worst-case hold,
  creates the order intent and appends a submit-outbox record. `CancelIntent`/`AmendIntent`, bind/
  reject/expire and `SettleFill` complete the lifecycle; a fill settles both maker and taker, fees
  and partial fills, and dedupes by `(engine_id, log_index, ordinal)`.
- **Coalesced placement (wire 6).** The gRPC `Submit` handler queues commands in a bounded channel
  and one writer drains up to 128 already-queued commands into a single `LedgerCommand::Batch`, so
  one WAL append/fsync covers an entire placement burst. Apply recurses through the normal command
  path, giving every sub-command its own sequence and response; clients never see the wrapper. The
  live gRPC rate is 8,010 durable intents/s at C=64 (16,258/s at C=256) with every-append fsync.
- **Order-entry contract.** The BFF defaults to ledger-only entry: it commits the intent and returns
  `202` with an `intent_id` and status URL as soon as the reservation is durable, without waiting for
  execution. The outbox dispatcher is the sole engine writer; it claims pages through a replicated
  lease so replicas share recovery across a leader change, and it dedupes a recovery attempt with the
  inline migration path. A positive `--order-wait-ms` opts back into waiting for the bind.
- **Burst-safe quarantine.** A Pending record is quarantined only after a prior replicated claim
  (the `attempts` count), because a burst can push every healthy queued record past the 100k-sequence
  window. The order becomes `Unknown` with the hold retained for operator reconciliation; a record
  that was merely queued is dispatched normally.
- **Engine ingestion and batch settlement.** A settlement ingestor reads the engine's
  `StreamEvents` log in `(log_index, ordinal)` order, converts exact fills to compact events and
  submits one atomic `ApplyEngineEvents` command per page. The engine cursor is stored with the
  postings; unknown sequences and overflowed fields stop the page instead of skipping it. Clearing
  can submit `SettleBatch` with a settlement id.
- **Binary internal API.** gRPC `Submit`, `GetAccount`, `GetOrder`, `GetOrderBySequence`, `GetCursor`
  and `PendingOutbox` carry versioned postcard payloads; IDs are fixed-width, success responses have
  no `String`, and JSON stays at the external BFF/UI edge.
- **Database is designed as a projection.** The journal/snapshot is the financial system of record; an async
  PostgreSQL projector is the next slice, not a prerequisite for the order path.
- **Runnable now.** The node binary serves the Raft and API listeners and initializes a one-node or
  multi-voter cluster.

The asset-ledger design, the full solution/alternative survey and the code-level Raft plan are in
[`docs/IN_MEMORY_ASSET_MANAGEMENT.md`](./docs/IN_MEMORY_ASSET_MANAGEMENT.md) and
[`docs/LEDGER_RAFT_IMPLEMENTATION.md`](./docs/LEDGER_RAFT_IMPLEMENTATION.md). The ledger implements
the intent/outbox lifecycle, engine event ingestion, fill/batch settlement, the claim/lease
dispatcher and the ledger-only BFF entry path. Dispatcher-side engine-batch coalescing (one engine
`Batch` plus one `BindOrders` per claimed page), a clearing policy service and the PostgreSQL
projector are the next milestones.

```shell
cargo test --manifest-path ledger/Cargo.toml
cargo bench --manifest-path ledger/Cargo.toml --bench wire
cargo run --manifest-path ledger/Cargo.toml --bin ledger -- \
  --id 1 --init --api-addr 127.0.0.1:27000 --raft-addr 127.0.0.1:27001 \
  --data-dir /tmp/matchengine-ledger
```

## 🗄️ Historical bars with TDengine

`market_data_system --history` adds a durable bar tier inside the existing service — no new crate
and no new public edge. A single writer folds the deterministic trade tap into sparse traded `1s`
rows plus materialized `1m` and `5m` rollups and upserts them into TDengine as canonical 18-decimal
text; `3m`…`3d` are read-time `INTERVAL` rollups (`30m` prefers `5m` when present, with a `1m`
fallback). Reads cast DECIMAL columns to `VARCHAR` and
parse with a strict scale-18 parser, so no `f64` or 96-bit client decimal can round a value. The
writer row carries the engine `market_seq` and its own trade cursor, which lets a replacement
resume from the newest row without a hot standby; readers are stateless and query TDengine
directly. `GET /klines` is Binance-shaped and dense, and the same rows seed the WebSocket
subscribe replay.

P0 and P1 are implemented and validated in the OrbStack lab: schema, trade-derived writer,
`/klines` and WS replay, plus the rolling trade spool, revisions/gaps, per-symbol Lease failover,
REST-tail gap repair and native `/bars?since=<seq>`. The archive importer and reconciler, gap-gated
reads, time-zone anchors and the three-dnode production topology remain open.

[![Historical bars: TDengine as the system of record](./docs/historical-bars-tdengine.png)](./docs/historical-bars-tdengine.html)

[Open the interactive Archify diagram](./docs/historical-bars-tdengine.html) ·
[Full design and measurements](./docs/HISTORICAL_BARS.md) ·
[Service configuration](./market_data_system/README.md)

The HTML above is the exported Archify artifact (route/lens views and image/SVG/WebM export); the
PNG is a still capture of that export for inline viewing.

## 🖥️ Trading terminal

[`trading_terminal/`](./trading_terminal/) is a Binance-style spot **and perpetual** trading UI and a **pure
frontend**: React + TypeScript with its own Vite build, no Rust dependency and no crate embedding.
nginx is deployment plumbing only; it serves the SPA and reverse-proxies `/md/*` to the global
market-data service and `/demo/api/*` to the order-system BFF on one origin, so the BFF's
same-origin guard passes without CORS changes. Order entry goes through the BFF with
`X-Demo-Action: submit`; the browser never calls engine `/write`.

The book ladder keeps the spread vertically centred with asks bottom-aligned above it and bids
top-aligned below it. The chart seeds up to 500 candles from the TDengine-backed `/md/klines`
endpoint on every symbol/interval change, then overlays live trade and `kline` frames without
reopening closed bars; the header reports the seeded count (`HISTORY 500` below).

Perpetual targets switch the header to `PERP`/isolated and add leverage,
base-volume limit/market orders, a reduce-only toggle, a ledger-backed
collateral wallet (deposit/withdraw) and a **Positions** tab. The local V1
stack is [`scripts/demo-perp-mvp.sh`](./scripts/demo-perp-mvp.sh); the
single-node spot+perp stack is
[`scripts/demo-local-mvp.sh`](./scripts/demo-local-mvp.sh); see
[`docs/PERPETUAL_MVP.md`](./docs/PERPETUAL_MVP.md) and
[`docs/RUNBOOK.md`](./docs/RUNBOOK.md#bare-metal-single-node-demo-no-orbstack).

![Spot trading terminal with order book, trade tape and chart](./docs/trading-terminal-spot.png)

![Perpetual trading terminal with mark/index strip, positions and collateral wallet](./docs/trading-terminal-perp.png)

The screenshots are the live OrbStack lab at <http://terminal.match-eu-1.example/> (spot GBP/USD and
perpetual BTC/USDT; lab/demo data, not exchange history). See
[`trading_terminal/README.md`](./trading_terminal/README.md) and
[`k8s_control_plane/deploy/terminal.yaml`](./k8s_control_plane/deploy/terminal.yaml) for the
deployment.

## ☸️ Kubernetes control plane

The engine trades one symbol per process, so a multi-symbol deployment is a fleet of independent
Raft clusters. [`k8s_control_plane/`](./k8s_control_plane/) is the reference control plane: it
models four-pod `SymbolShard`s that pack several single-symbol engine processes per pod, validates
placement and ports, renders the StatefulSet/Services/PDB/NetworkPolicy set, and plans bootstrap,
membership, routing and same-version upgrades. The manager API/GUI owns the symbol catalog, RBAC,
approvals and the allowlisted engine-console proxy. It can reserve empty shards, place a new symbol
into a reserved or existing shard with the next free slot/port, and prepare a shadow migration plan
for an existing symbol. Supervisor-mode shards add a symbol by changing only the ConfigMap, so
existing engine processes keep running; containers-mode additions require an explicit restart
opt-in.

The same control plane supports graceful shutdown and start of one symbol, retaining its slot,
ports and PVC and recovering its WAL/snapshot without a new `/init`. An idle shard can be dropped
with an explicit choice to keep the PVCs for a later restore or delete them irreversibly. Desired
state can use the JSON demo store or the CRD backend, which writes the nine `matching.io` CRDs
through the Kubernetes API server (etcd underneath) and refreshes its cache from informers. A
Lease-elected operator watches the CRDs, applies/prunes the rendered workloads, labels dedicated
leader pods, writes shard/deployment/route status, bootstraps/configures each Raft group, rolls
containers one pod at a time behind a quorum gate, applies PVC retention windows and performs
cross-shard cutover/rollback with a distinct Raft ID range. The architecture scales to thousands
of single-symbol engines and their four-voter process instances across shards and cells.

[![Kubernetes control plane, engine shards, order systems, market data and historical bars](./docs/kubernetes-console-architecture.png)](./docs/kubernetes-console-architecture.html)

[Open the interactive diagram](./docs/kubernetes-console-architecture.html) ·
[Design and CRDs](./docs/KUBERNETES_CONTROL_PLANE.md) ·
[etcd storage](./docs/ETCD_STORAGE.md) ·
[Local test plan](./docs/KUBERNETES_LOCAL_TESTING.md) ·
[Reference demo](./k8s_control_plane/README.md)

![Kubernetes control plane manager GUI](./docs/kubernetes-control-plane.png)

The manager GUI's **matching engine** view: the live `fx-eu-01` shard hosts `eurusd` and
`gbpusd`, both Ready, with per-pod requests, placement and release validation, per-process console
links and observed leaders. The manager also has **market data** (terminal and fast WebSocket
tiers) and **order systems** (user-ID shards, Demo order desk links and an image picker) views.

## 🔒 Security and deployment boundary

The HTTP API and the gRPC listener (HTTP port + 1000, Raft, `MatchEngineApi` and events) are **plaintext and unauthenticated by
design**. This is an internal matching engine, not an internet-facing gateway: run it only on
loopback or a trusted private network, firewall both ports, and terminate TLS plus client
authentication at the gateway in front of it. TLS/mTLS and API authentication are intentionally
not implemented in this process, where they would add latency without protecting a public surface.

The node logs a warning when it is bound to a non-loopback address. Request handling is bounded at
the edge, before Raft proposes anything:

| Surface | Limit |
|---|---|
| Application/management JSON bodies | 1 MiB (`MAX_REQUEST_BODY_BYTES`) |
| `client_order_id` | 1–128 bytes, ASCII letters/digits plus `. _ - :`; empty rejected |
| `/read` key | 1–128 printable ASCII bytes |
| `/events` page size | 1–1000 events |
| `/events` long-poll wait | 0–1000 ms (`wait_ms`) |
| `/write_batch` | 1–128 non-nested requests, unique `client_order_id`s |
| gRPC Raft message | 64 MiB (`MAX_MESSAGE_SIZE`) |
| gRPC snapshot stream | 256 MiB total (`MAX_SNAPSHOT_BYTES`), checked before each chunk is staged |

Malformed JSON and invalid fields return `400`; oversized bodies return `413`. The replicated
`client_order_id` dedupe map retains at most 262,144 records, so the key bound also bounds its
memory.

## 📊 Performance

Headline numbers from the reference machine (Apple M4, Rust 1.93.1, release bench profile). Book-only
rows exclude HTTP, Raft and WAL; replicated rows use four in-process loopback voters with WAL fsync
disabled. Methodology, percentiles, durability modes and caveats are in
[`docs/PERFORMANCE.md`](./docs/PERFORMANCE.md).

**Laptop footprint.** The complete 12-process Rust path — two engines, two ledgers, BFF,
market-data service and workers — measured about **257 MiB RSS** in the debug demo with both
simulators trading, and about **153 MiB** in release with market data and no terminal. `top`
sampled the busy matching and ingestion processes at 1–2% CPU each. The Vite dev server is a
separate ~130 MiB development process; production serves the built terminal as static files from
nginx. Reproduce the snapshot with `ps`/`top` in the
[bare-metal runbook](./docs/RUNBOOK.md#resource-footprint-on-a-laptop).

**Ledger-only order entry (2026-12-04, OrbStack lab).** Placement no longer pays one WAL fsync per
order: the ledger API coalesces every `Submit` that queued behind the in-flight write into one
`Batch` Raft entry. The BFF commits the durable reservation and returns `202`; execution (the
dispatcher's engine write and bind) is a separate, later step.

| Workload | Result |
|---|---:|
| Durable `PlaceIntent` over gRPC, C=1 / 8 / 32 / 64 / 256 | 61.6 / 1,889 / 5,047 / **8,010** / **16,258** intents/s |
| BFF placements (IOC, in-cluster HTTP), C=1 / 8 / 32 / 64 / 128 | 220 / 844 / 2,795 / 4,244 / **6,752** orders/s |
| BFF placements, C=128 with two BFF replicas | **8,907** orders/s |
| Execution drain, one engine write + one bind per record | ~20–25 orders/s against the lab engine's every-append fsync |

The old 465 orders/s ceiling came from one Raft entry per write through a single starved ingress
controller. The coalescer alone raised the durable C=64 intent rate from 6,945 to 8,010/s (+15%);
the rest of the headroom is the ingress CPU fix and the fsync amortisation. The `202` contract is a
durable reservation, not a fill: the dispatcher is still one engine write and one ledger bind per
outbox record, which is the next batching slice
([`docs/QUEUE_OF_QUEUES.md`](./docs/QUEUE_OF_QUEUES.md)). These are OrbStack lab numbers with three
voters and every-append fsync, not the Apple M4 reference machine; method and per-concurrency
percentiles are in [`docs/ORDER_SYSTEM_BENCH.md`](./docs/ORDER_SYSTEM_BENCH.md).

**Standout order-book gains (2026-11-26).** Indexed parked stops, GTD deadlines and pegged orders
removed three scans that previously ran on every request:

| Path | Before | After |
|---|---:|---:|
| Book-only realistic replay (`replay_mix`) | 616k ops/s | **3.09M ops/s** (~5x) |
| Peg discovery, 5k-order book, no pegs | ~19 µs/apply | **0.41 µs/apply** (~45x) |
| Peg discovery, 32 pegged orders | ~16–19 µs/apply | **2.3 µs/apply** |

Remaining open items are in the [order-book performance review](./docs/ORDER_BOOK_PERFORMANCE_REVIEW.md);
before/after evidence is in [`docs/PERFORMANCE.md`](./docs/PERFORMANCE.md).

**Standout apply-path gains (2026-11-26).** Responses are now built only when a client is waiting,
and a batch publishes through the sink once instead of once per sub-request:

| Path | Before | After |
|---|---:|---:|
| `apply_path` rest / cancel / fill allocations per entry | 3.17 / 3.00 / 4.00 | **0.17 / 0.00 / 1.00** |
| Batch-rest allocations / requested bytes per entry | 1.19 / 1,875 B | **0.21 / 1,141 B** |
| Id-bearing Place allocations per entry | 3.32 | **2.32** |

Remaining open items are in the [apply-path performance review](./docs/APPLY_PATH_PERFORMANCE_REVIEW.md);
measurements are in [`docs/PERFORMANCE.md`](./docs/PERFORMANCE.md).

| Workload | Result |
|---|---:|
| Order-book deep sweep (100 levels) | 11.66M fills/s |
| Order-book deep cancels | 19.63M cancels/s |
| BBO advance / BBO query | 20.37M advances/s / 434.5M queries/s |
| Realistic mixed replay (add/cancel/amend/stop/iceberg/taker) | 3.09M ops/s |
| Replicated writes, 512 in flight (pre-connected) | 114,484 writes/s, p99 5.76 ms |
| Replicated writes, 1,024 in flight (pre-connected) | 99,330 writes/s, p99 8.74 ms |
| Replicated sequential 128-order batches | 227,319 orders/s |
| Replicated 100 x 32 concurrent batches | 216,163 orders/s |
| Local-lease linearizable reads (1 / 64 readers) | 27,357 / 56,924 reads/s; p50 34.8 / 53.5 µs |
| Local-lease follower reads (1 / 64 readers) | 12,564 / 39,473 reads/s; p50 78.4 / 198.1 µs |
| Local-lease event reads (1 / 64 readers) | 8,224 / 45,243 reads/s; p50 118.8 µs / 1.34 ms |
| Market-data feed (null sink) | 495k fills/s, 0 drops at an 8,192-frame queue |
| WAL append / read, no fsync (storage-only) | 2.15M / 5.66M entries/s |

Book-only figures are best-case single-process order-book numbers, not end-to-end capacity. The four-node
rows use a 3-of-4 quorum on loopback with all nodes in one process; they do not model cross-host
network latency, independent disk contention or host failure. Pre-connected writes plateau at
512–1,024 in flight; the earlier connection-storm sweep included TCP setup and understated
capacity. Every-append durability is much lower on the single-node sequential path (262 writes/s)
but still reaches 180k orders/s for 100 x 32 batches on one node; see PERFORMANCE.md for that
trade-off.

**Recommended production profile.** For maximum throughput, leave `RAFT_WAL_FSYNC_MS` unset
(default; requires at least four voters), keep `RAFT_CORE_WORKERS` unset and the OpenRaft
`300/1/0` defaults, and use `/write_batch` with 32–128 orders. The server caps concurrent
`/write` and `/write_batch` requests at 1,024 per node by default; excess requests receive `429`
and should be retried with backoff. Lower `--max-inflight-writes` to `512` for a tighter tail at
roughly 1,024 concurrent clients, or set it to `0` to disable rejection; tune the value against
the deployment load. Keep the default local-lease reads only when NTP/PTP keeps clock drift bounded;
otherwise set `--read-policy read_index`.
If acknowledged writes must survive an unclean crash, set `RAFT_WAL_FSYNC_MS=0` and batch writes
to amortize the fsync. Do not use the 10 ms fsync mode, 1 ms batch linger, 1,024-entry
payload/purge settings, async WAL or thin LTO; none beat the defaults. See
[production configuration decisions](./docs/PERFORMANCE.md#production-configuration-decisions-2026-11-08).

## 📈 Observability UI

One Grafana dashboard covers Raft and market-data rates, scrape health, alerts and operator
reconcile/rollout counters. Installation, verification and the other views are in
[`docs/OBSERVABILITY.md`](./docs/OBSERVABILITY.md).

![Grafana lab observability dashboard](./docs/grafana-observability.png)

## 📚 Documentation and testing

- [Engine README](./match_engine/README.md) — build/run, engine configuration and internals.
- [API](./docs/API.md) — HTTP application/admin routes, the gRPC Raft service and `MatchEngineApi`.
- [Storage](./docs/STORAGE.md) — WAL, snapshots, recovery and dump tools.
- [Matching](./docs/MATCHING.md) — order types and amendment rules.
- [Match-result delivery](./docs/MATCH_RESULTS.md) — events, cursors and idempotency.
- [Testing](./docs/TESTING.md) — cluster suite, replay matrix and failure tests.
- [Performance](./docs/PERFORMANCE.md) — measured baselines and methodology.
- [Placement benchmark](./docs/ORDER_SYSTEM_BENCH.md) — ledger-only order-entry throughput, fsync modes and execution latency.
- [Queue-of-queues batching](./docs/QUEUE_OF_QUEUES.md) — the implemented submit coalescer and the dispatcher/ingestor batching design.
- [Market-data on Kubernetes](./docs/AERON_K8S_MESSAGE_BUS.md) — market-data message bus, multicast constraints and scale-out profiles.
- [Lab observability](./docs/OBSERVABILITY.md) — metrics-server for HPA CPU, Prometheus bridge, operator metrics, alerts, Grafana dashboard and Loki log shipping.
- [Ledger service](./ledger/README.md) — Raft-replicated in-memory asset ledger, gRPC API, snapshots and tests.
- [Perpetual ledger](./perp_ledger/README.md) — separate Raft perpetual ledger; dispatcher/ingestor hardening, leases, amend, the margin/risk core, mark-based TP/SL decisions, the D21 router and the spot escrow/collateral bridge are landed; next is the live mark service.
- [Perpetual V1 MVP](./docs/PERPETUAL_MVP.md) — one-command stack, wallet bridge, trade and position walkthrough.
- [Perpetual design](./docs/PERPETUAL_DESIGN.md) — position/margin, mark/funding, liquidation/insurance/ADL, bridge and the open decisions.
- [Perpetual scale audit](./docs/PERPETUAL_SCALE_AUDIT.md) — thousands of symbols, ~1M positions, WAL/snapshot and sharding math.
- [Perpetual industry notes](./docs/PERPETUAL_INDUSTRY_NOTES.md) — Binance/OKX/Bybit/Hyperliquid/dYdX/Deribit mechanics and sources.
- [Ledger recovery matrix](./docs/LEDGER_RECOVERY_MATRIX.md) — crash, eviction, quarantine and resync scenarios.
- [In-memory asset design](./docs/IN_MEMORY_ASSET_MANAGEMENT.md) — holds, double-entry postings, the solution survey and the database projection contract.
- [Ledger Raft implementation](./docs/LEDGER_RAFT_IMPLEMENTATION.md) — OpenRaft reuse, gRPC transport, snapshots, slices and performance.
- [Trading terminal](./trading_terminal/README.md) — the React/TS spot/perpetual client, wallet bridge, positions, deployment proxy and TDengine-seeded chart.
- [Historical bars](./docs/HISTORICAL_BARS.md) — TDengine schema, exact-decimal contract, HA contract and measurements; the [interactive Archify export](./docs/historical-bars-tdengine.html) is checked in beside its PNG preview.
- [Runbook](./docs/RUNBOOK.md) — cluster, upgrade, migration and recovery procedures.
- [Third-party investigations](./docs/THIRD_PARTY_INVESTIGATION.md) — external engine reviews.
- [TODO](./TODO.md) — current priorities and roadmap.

```shell
cargo test --manifest-path match_engine/Cargo.toml --locked
cargo test --manifest-path k8s_control_plane/Cargo.toml --locked
cargo test --manifest-path market_data_system/Cargo.toml --locked
cargo test --manifest-path order_system/Cargo.toml --locked
cargo test --manifest-path ledger/Cargo.toml
cargo test --manifest-path perp_ledger/Cargo.toml --locked
```

## 📬 Contact and credits

- Google Chat: [rshen.sy@gmail.com](https://chat.google.com/u/0/dm/rshen.sy@gmail.com)
- This project is a fork from
  [example-raft-kv](https://github.com/datafuselabs/openraft/tree/main/example-raft-kv) in the
  [OpenRaft](https://github.com/datafuselabs/openraft) project.
- Special thanks to the Databend community and Zhang Yanpo for their support.

## 📄 License

MIT — see [`LICENSE`](./LICENSE).

The project started as a fork of
[example-raft-kv](https://github.com/datafuselabs/openraft/tree/main/example-raft-kv) in the
[OpenRaft](https://github.com/datafuselabs/openraft) project, which is dual-licensed under MIT or
Apache-2.0. The original copyright and license notices continue to apply to code derived from it;
this repository is distributed under the MIT license in `LICENSE`.
