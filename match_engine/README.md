# ⚡ match_engine

**Shared foundation for the [Spot](../README.md#spot-service),
[Perpetual](../README.md#perpetual-service),
[Delivery futures](../README.md#delivery-futures) and
[Options](../README.md#options-service) services.** The engine is the Raft-replicated,
deterministic matching core all four services run: it owns the replicated order book,
WAL/snapshots, gRPC Raft transport, event log and market-data feed. It is deliberately balance-agnostic: the
[spot ledger](../ledger/README.md) and [perp ledger](../perp_ledger/README.md) own balances, holds or
margin, and settlement.

| Service | Engine role |
|---|---|
| ♾️ **Perpetual** | Executes perp limit/market/reduce-only orders; fills feed the perp ingestor and the position/margin core |
| 💱 **Spot** | Executes spot orders; fills feed the spot ingestor and hold/fee settlement |
| 🚚 **Delivery futures** | Executes one single-symbol contract per engine process/Raft group, packed into a supervisor shard; fills feed `delivery-ingestor` and inverse position/margin settlement |
| 📈 **Options** | Runs one contract per engine process/Raft group; fills feed the options ingestor and position/margin core |

See the [root README](../README.md) for the multi-service overview, demos, Kubernetes control plane,
security boundary and benchmark headline table.

**Options V1 is implemented.** Each contract keeps one unchanged single-symbol engine
process/Raft group, managed by a contract-family supervisor. The live QQQ chain uses the existing
**supervisor mode** to pack 82 contracts into one **3-pod family shard** (one engine process per
contract per pod; each contract group has one voter per pod), so the engine itself needs no option
fields or multi-book state; dedicated shards remain for hot/single contracts. A multi-book engine
group is a deferred alternative for a much denser live chain. The
[options design](../docs/options/OPTIONS_SYSTEM_DESIGN.md) §2.2,
[grouping note](../docs/options/OPTIONS_ENGINE_GROUPING.md),
[survey](../docs/options/OPTIONS_SYSTEM_SURVEY.md) and
[live-contract billboard](../docs/CONTRACT_BILLBOARD.md) cover the shape and reuse map.

**Delivery futures V1 is implemented.** Each delivery contract is one single-symbol engine group;
the quickstart packs BTC/ETH current+next quarter into one 3-pod packed supervisor shard
(`processes.json` adds/removes slots without a pod restart), with zero engine fee rates because the
delivery ledger computes base-coin fees. See the
[delivery architecture diagram](../docs/delivery-futures.html) and
[delivery docs](../docs/delivery/README.md).

## 🏗️ Architecture

<p align="center">
  <a href="../docs/matchengine-raft-spot-perp.html"><img src="../docs/matchengine-raft-spot-perp.png" alt="matchengine-raft spot and perpetual platform architecture" width="1000"></a>
</p>

The overall architecture: order entry is ledger-only; the **Outbox dispatcher** is the sole engine
writer; each **Symbol engine** is its own Raft group, one symbol per process. The
[interactive spot/perp architecture diagram](../docs/matchengine-raft-spot-perp.html) is
source-linked and also shows the separate spot and perpetual ledgers, the collateral bridge, the
NATS market-data bus, the market-data/TDengine plane and the Kubernetes control plane.

## 🚀 Build and run

Rust 1.95 or later is required (edition 2024). `protoc` is not required: the build script vendors it.

```shell
cargo build --release
cargo run --release --bin matchengine-raft -- --id 1 --http-addr 127.0.0.1:21001
```

The HTTP API listens on `--http-addr`; Raft peer RPCs and the trusted-service
`MatchEngineApi` use gRPC on `port + 1000`. There is no `--transport` switch. The order-system and
clearing workers use the gRPC API; set `MATCHENGINE_HTTP_WRITES=0` after migration to make the JSON
`/write` routes unavailable. The binary handles SIGTERM/SIGINT and drains through
`MatchEngineNode::run_until`, which matters in containers where it is PID 1.

A single node must be initialised with an empty JSON array:

```shell
curl -s -X POST http://127.0.0.1:21001/init -H 'content-type: application/json' -d '[]'
```

Start a local four-node cluster (and keep it for inspection) with:

```shell
../scripts/open-cluster.sh
../scripts/test-cluster.sh status
../scripts/test-cluster.sh stop
```

Four is the default because `RAFT_WAL_FSYNC_MS` unset (no fsync) requires at least four voters.
Set `RAFT_WAL_FSYNC_MS=0` for fsync every append, which permits one- or three-voter groups.
Membership commands, quorum sizing and the `min_voters` rules are in
[`docs/VOTER_SIZING.md`](../docs/VOTER_SIZING.md).

The runbook covers manual startup, membership changes, failure drills and recovery
([`docs/RUNBOOK.md`](../docs/RUNBOOK.md)). The OrbStack Linux lab is documented in
[`docs/ORBSTACK_LAB.md`](../docs/ORBSTACK_LAB.md). For a complete laptop exchange (spot + perp,
BFF, market data, terminal and simulators), start with
[the bare-metal demo](../docs/RUNBOOK.md#spot-perpetual-and-options-simulators).

## ⚙️ Engine configuration

| Setting | Purpose |
|---|---|
| `--id`, `--http-addr` | Raft node ID and HTTP listener; gRPC is HTTP port + 1000 |
| `--data-dir`, `--instance-prefix` | Durable root and node directory prefix (default `/tmp/matchengine-raft`, `matchengine`) |
| `--id-offset` | Adds to `--id` for both the Raft node ID and data-directory suffix; migration shadows use a non-overlapping range |
| `--read-policy local_lease\|lease\|read_index` | Leader-consistent read path; `local_lease` is the default, `read_index` forces a fresh quorum round |
| `--max-inflight-writes N` | Per-node write request cap for JSON and gRPC writes (default 1024, `0` disables both bounds) |
| `--max-inflight-write-orders N` | Per-node in-flight order-unit budget; each batch request costs its order count (default 8192, `0` disables the order bound) |
| `--max-wal-append-bytes N` | Splits one apply batch into byte-bounded WAL writes (default 8 MiB, `0` disables) |
| `--snapshot-interval-ms N` | Snapshot timer; `0` disables only the timer, not the log-count policy |
| `--max-snapshot-bytes N` | Maximum encoded snapshot bytes, enforced by the builder, gRPC sender and receiver; use the same value on every voter (default 256 MiB) |
| `--match-event-log FILE` | Node-local JSONL debugging sink, not replicated |
| `--market-data-log FILE` | Deterministic market-data JSONL sink |
| `--async-wal` | Async WAL: page-cache append with background fsync (overlaps replication via `broadcast_submitted_on_append`); requires `--features async-wal` and `RAFT_WAL_FSYNC_MS=0` |

Important environment variables:

- `RAFT_WAL_FSYNC_MS` — unset = no fsync (default; requires at least four voters), `0` = every
  append, `N > 0` = periodic every N ms.
- `RAFT_CORE_WORKERS` — positive value runs OpenRaft on a dedicated `raft-worker` runtime
  (the quickstart shard template sets `raft.coreWorkers: 2` for tail latency).
- `MATCHENGINE_READ_POLICY`, `MATCHENGINE_MAX_INFLIGHT_WRITES`, `MATCHENGINE_MAX_INFLIGHT_WRITE_ORDERS` — defaults for the flags above.
- `MATCHENGINE_MAX_SNAPSHOT_BYTES` — default for `--max-snapshot-bytes` (256 MiB).
- `MATCHENGINE_ASYNC_WAL` — enables the async WAL (`--async-wal`).
- `MATCHENGINE_HTTP_WRITES=0` — refuses order mutations on JSON `/write` and `/write_batch`; the
  gRPC `MatchEngineApi.Write` remains the internal order-entry path. `ConfigureSymbol` stays
  available for the operator.

Cargo features: `async-wal`, `market-data-aeron` (Aeron egress; add `aeron-precompiled` on macOS
or Linux x86_64 to use the published binaries, or omit it for a native arm64 source build) and
`profiling` (OpenRaft runtime histograms).

## 🧱 Engine internals

1. **Raft storage** ([`src/store/`](./src/store))
   - Segmented, checksummed WAL in `log/*.wal` with torn-tail recovery.
   - Vote and purge state in an atomically rewritten `log/state`.
   - In-memory state machine made durable by atomic `snapshot/current.snap` files; snapshot build,
     gRPC send and install all enforce `--max-snapshot-bytes` on every voter.

2. **Network layer** ([`src/network/`](./src/network))
   - gRPC Raft RPCs for append, vote, pre-vote, snapshot install and stream append.
   - Separate replication, heartbeat and snapshot channels per peer.
   - Trusted-service gRPC `MatchEngineApi` (`Write`, `Read`, `Events`, `EventsStatus`, `NodeStatus`).
   - Application/management HTTP APIs, embedded console, health and readiness probes.

3. **Matching engine** ([`src/order_book/`](./src/order_book))
   - Price-time priority book with GTC/IOC/FOK/GTD/Day, market, market-to-limit, post-only,
     iceberg, stop-market, stop-limit, trailing-stop and pegged orders, plus STP modes.
   - Deterministic `apply`; no wall clock in the matching path.
   - `OrderBook::execute_order` is the full lifecycle; `place_order` returns only fills.
   - Incremental live-order sequence indexing keeps client-id submission cleanup bounded, and
     trailing-stop/peg maintenance updates only affected references; `apply_path --submission`
     gates allocation growth at 300k live idempotent orders.

4. **Market-data egress** ([`src/market_data/`](./src/market_data))
   - `apply` hands match events and a depth journal to a bounded `try_send` tap.
   - A leader-gated tokio task keeps a shadow book, derives BBO/OHLC bars and encodes wire v7.
   - JSONL debugging sink and feature-gated Aeron publisher (streams 2001–2007).

## 🧪 Tests and documentation

```shell
cargo test --locked
cargo test --features async-wal --test cluster async_wal --locked
cargo test --features market-data-aeron,aeron-precompiled --lib market_data::aeron --locked
cargo bench --bench apply_path -- --submission --check
```

- [API reference](../docs/API.md)
- [Storage, WAL and recovery](../docs/STORAGE.md)
- [Matching and amendments](../docs/MATCHING.md)
- [Match-result delivery](../docs/MATCH_RESULTS.md)
- [Market-data plan](../docs/MARKET_DATA_PLAN.md)
- [Testing](../docs/TESTING.md)
- [Performance methodology and baselines](../docs/PERFORMANCE.md)
- [Project structure](../docs/PROJECT_STRUCTURE.md)
- [Roadmap](../TODO.md)

The engine crate is self-contained; the standalone demos and control plane live one level up and
have their own manifests and READMEs.

## 📄 License

MIT — see [`LICENSE`](./LICENSE). The project started as a fork of
[example-raft-kv](https://github.com/datafuselabs/openraft/tree/main/example-raft-kv) in the
[OpenRaft](https://github.com/datafuselabs/openraft) project; the original notices continue to
apply to derived code.
