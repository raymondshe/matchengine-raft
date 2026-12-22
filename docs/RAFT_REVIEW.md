# OpenRaft utilization review

> **Status (2026-12-16): historical review record, condensed with resolutions.**
> Date: 2026-11-06; scope: OpenRaft storage/transport usage and unused OpenRaft 0.10 APIs.
> Version reviewed: `openraft 0.10.0-alpha.37` (now pinned to stable `0.10.2`; the
> `AppendResult` conversion is documented in `AGENTS.md`). The P1 quick wins were implemented
> 2026-11-06; S3/S4 and snapshot-transfer recommendations followed; the remaining optional items
> live in `TODO.md` (`#30` optional engine work, `#42` read offload, `#41c`/`#43`
> performance/scale); the Raft edge-case acceptance evidence closed under `#26` is recorded in
> [`RAFT_EDGE_CASE_TEST_MATRIX.md`](./RAFT_EDGE_CASE_TEST_MATRIX.md). This file keeps the findings
> and why each choice was made.

## Executive summary and implementation status

The transport already uses OpenRaft's modern path: `RaftNetworkV2::stream_append` on both sides for
replication/heartbeats; custom cancellable chunked `full_snapshot`; Pre-Vote with a dedicated RPC;
separate replication/heartbeat/snapshot channels. Storage is solid: segmented WAL with one fsync per
append batch, atomic snapshots, torn-tail recovery, snapshot build outside the state-machine lock.
The opportunities were configuration alignment, snapshot copying/transfer overhead, async WAL,
HTTP/2/heartbeat tuning and exposing unused OpenRaft metrics/controls.

**Resolved since the review:** `default_raft_config` sets `replication_lag_threshold = 150_000`
(above 100k `LogsSinceLast` policy) and `heartbeat_min_interval = Some(500)`; HTTP/2 windows/keepalive
tuned on server/client; `full_snapshot` uses `RPCOption::snapshot_chunk_size()` (capped 8 MiB);
`/ready`/`/health` expose `recovered` and readiness waits for `Raft::wait_for_recovery` covering
the durable log tail; snapshot data is `Arc<[u8]>`; received snapshots stage/validate on disk;
`--max-wal-append-bytes` (default 8 MiB) caps append writes under one lock/fsync with rollback;
async WAL prototype (`async-wal` feature, opt-in, lab-only; not productionized); `/metrics` exposes
data/server/transport metrics and optional profiling runtime stats; `runtime-config`, purge-log
action and console actions implemented; `local_lease` reads with core `lease` and `read_index`
options; `client_write_many` not used for `/write_batch` because one `Batch` entry already gives
one WAL/apply. Open/parked: async-WAL productionization (`#30`), optional transport/profile
experiments and read-offload/follower benchmark evidence (`#42`), multi-host/no-fsync evidence
(`#10`); no behavior change requires re-reviewing the rejected alternatives.

## Transport and storage usage that should be kept

- **Bidirectional pipelined replication:** `stream_append` over `AppendStream`; server feeds
  requests into `Raft::stream_append`; OpenRaft replication and heartbeat workers use it.
- **Streamed snapshots:** fixed-size chunks streamed with offset/size validation and cancellation;
  role channels prevent snapshots head-of-line-blocking heartbeats; snapshot build captures state
  under lock then encodes/writes on blocking pool.
- **Pre-Vote** enabled and wired; **one fsync per append batch** (plus configurable periodic/no
  fsync with documented durability trade-offs); **existing observability** (`/metrics`, `/health`,
  `/ready`, snapshot trigger, election, transfer, console runtime config/purge).

## Findings and resolutions

### Storage

- **S1 `replication_lag_threshold` mismatched snapshot policy (fixed).** Default 5,000 below 100k
  snapshot policy risked snapshot churn; now 150,000.
- **S2 WAL append blocked RaftCore on fsync (resolved by policy/offload).** WAL append/fsync runs on
  blocking pool / configurable fsync task; async WAL prototype defers sync and serves pending entries
  from memory (`truncate_after`/`purge` flush first), opt-in only.
- **S3 snapshot data copied on read/build (fixed).** Cached/built snapshot data is `Arc<[u8]>`;
  received snapshots stage to validated files; snapshot encode/write outside state lock.
- **S4 WAL append bounded by entry count not bytes (fixed).** `--max-wal-append-bytes` splits one
  apply batch into byte-bounded writes under one disk lock/fsync, never splits entries, rolls back a
  failed chunk and removes segments it created.
- **S5 `save_committed` not durable until next append (accepted + readiness gate).** The marker is
  covered by the next append; `/ready` waits for recovery/commit to cover the durable log tail and
  `/health` exposes `recovered`, avoiding a second fsync per commit.
- **S6 purge tuning coupled to snapshot policy (reviewed).** Documented policy/benchmark trade-off;
  config knobs plus runtime config/purge action exist; no unsafe automatic tuning.

### Transport

- **T1 heartbeat suppression disabled (fixed).** `heartbeat_min_interval = Some(500)` suppresses
  redundant heartbeats under sustained replication.
- **T2 HTTP/2 flow-control windows left at defaults (fixed).** Role-specific window/keepalive
  profiles tuned for heartbeat/replication/snapshot and server; safe keepalive/limits in AGENTS.
- **T3 `RPCOption::snapshot_chunk_size` ignored (fixed).** `full_snapshot` honors the option (capped
  8 MiB), replacing fixed 256 KiB chunks.
- **T4 role-specific network clients implicit (fixed).** `GrpcNetworkFactory` creates distinct
  channels per role; preconnect/client behavior documented and benchmarked.
- **T5 payload/in-flight limits OpenRaft defaults (reviewed/fixed where needed).** gRPC/message/
  snapshot caps, admission and server limits documented; keep defaults unless measured.
- **T6 optional transport improvements (parked, TODO `#30`).** Optional codecs/compression/larger
  frames/benchmark experiments only with measured hypotheses; no speculative changes.

### Unused OpenRaft/adjacent APIs (status)

Already adopted: data/server metrics, profiling runtime stats, `wait_for_recovery`, runtime config,
guarded purge-log action, `LeaseRead`/`local_lease` with `ReadIndex` fallback, console events,
snapshot trigger, election/transfer. Parked/minor: `on_leader_change` callbacks to replace market-
data metrics polling; `client_write_many` not recommended for `/write_batch` (one `Batch` entry is
already one WAL record/apply).

## Priority summary and verification history

| Priority | Item | Status |
|---|---|---|
| P1 | Align `replication_lag_threshold` with `LogsSinceLast(100_000)` | Done |
| P1 | `heartbeat_min_interval` (~500 ms) | Done |
| P1 | HTTP/2 windows + server keepalive | Done |
| P1 | Honor `RPCOption::snapshot_chunk_size` | Done |
| P1 | Review `save_committed` durability and recovery readiness | Done (readiness gate) |
| P2 | Snapshot `Arc` data | Done |
| P2 | WAL append byte cap / payload tuning | Done |
| P2 | Role-specific clients + preconnect | Done/measured |
| P2 | Expose data/server metrics | Done; optional profiling feature |
| P3 | Async WAL append | Prototype landed, off by default; productionization parked |
| P3 | Runtime config, purge action, lease reads | Done; core lease/read_index selectable |
| P3 | Snapshot compression/larger frames/optional transports | Parked with `#30` |

**Verification discipline (retained):** changes in this area should run `cargo test` (including
cluster integration), `cargo bench --bench storage` (WAL append/read/reopen), `cargo bench --bench
e2e` (write latency/throughput), `test_snapshot`/`test_late_join` (snapshot/learner catch-up), and a
3-node `RUST_LOG=matchengine_raft=debug` run to inspect `gRPC AppendEntries stream opened` counts
for heartbeat suppression. The 2026-11-06 validation ran 55 cluster/integration tests, health/
snapshot/late-join/cluster tests, market-data tests, Clippy/fmt; post-change medians (sequential
`/write` 262/s p50 3.96 ms p99 5.17 ms, concurrent 17,245/s, storage append 25,547 entries/s) are
recorded in [`PERFORMANCE.md`](./PERFORMANCE.md); latter benchmark/production profiles are in that
document and `AGENTS.md`. A dedicated before/after heartbeat-stream-count and snapshot-transfer-time
measurement remains optional evidence (`#42`), while P2/P3 storage/observability items are
tracked in `TODO.md` (`#30`, `#41c`, `#42`, `#43`).
