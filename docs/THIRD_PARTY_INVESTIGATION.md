# Third-party matching-engine investigations

> **Status (2026-12-16): historical external-repo survey; condensed to verdicts, transferable
> lessons and open guardrails.** The performance conclusions and adopted measurement rules live in
> [`PERFORMANCE.md`](./PERFORMANCE.md) ("External optimization notes" and the book/apply-path
> sections); code-backed book opportunities are in
> [`ORDER_BOOK_PERFORMANCE_REVIEW.md`](./ORDER_BOOK_PERFORMANCE_REVIEW.md); active follow-ups are in
> [`TODO.md`](../TODO.md); the Binance market-data survey fed [`HISTORICAL_BARS.md`](./HISTORICAL_BARS.md).
> This file records what was reviewed, what transferred and what was rejected; the full reviews and
> reference URLs remain in git history.

Review dates: 2026-11-01, re-reviewed 2026-11-04; benchmark survey 2026-11-10; Apex 2026-11-16;
pitlane 2026-11-21; Binance Spot API 2026-11-22. Sources were public READMEs/specs and selected
source files; other projects' tests were not run here; Apex's engine/model classes were compiled
locally and a small benchmark/cancel probe rerun (Apple M4/OpenJDK 25; Spring tests not run);
Binance archive samples were downloaded/decompressed, live hosts were unreachable so runtime
cadence claims were doc-derived. No code was copied; all references are documentation/reference
material. Pitlane is MIT but single-commit/one-star; treat self-reported claims cautiously unless
source-checked.

| Project | Revision | License | Primary value |
|---|---|---|---|
| [AsthaMishra/matching-engine](https://github.com/AsthaMishra/matching-engine) | `2a74c3f` (2026-08-14) | None exposed | Hot-path order-book layout, binary gateway, measurement discipline |
| [wasif-exe/wire](https://github.com/wasif-exe/wire) | `abd2bf2` (2026-10-19) | MIT | Low-level layout/allocator/MPMC ideas and a cautionary benchmark case |
| [llc-993/matching-core](https://github.com/llc-993/matching-core) | `2cb21c0` (2026-01-03) | None exposed | Feature breadth, WAL/snapshot attempt, integration/benchmark caution |
| [flash1-dev/matching-engine-benchmark](https://github.com/flash1-dev/matching-engine-benchmark) | `424e4e5` (2026-10-16) | MIT (vendored parts separate) | 249-engine differential benchmark, consensus oracle, conformance battery, worst-case methodology |
| [ronitgupta138/Apex-Matching-Engine](https://github.com/ronitgupta138/Apex-Matching-Engine) | `a31909c` (2026-11-13) | MIT | Java/Spring teaching engine; case study in documentation-vs-code and benchmark scope |
| [zzxscodes/pitlane](https://github.com/zzxscodes/pitlane) | `ece9c8a` (2026-11-21, v1.0.0) | MIT | Shared-memory fail-closed desk, ordered pre-trade gate, mode-isolated RBAC, CI/latency discipline |
| [Binance Spot API](https://github.com/binance/binance-spot-api-docs) | `a049a2b`/`adfd443` (2026-11-11) | Documentation/API terms | Kline publication/finality, dense-bar/archive semantics, backfill economics |

## Part I — AsthaMishra/matching-engine

Five Rust crates: `matching-core` (pure book/types), sharded worker runtime, OUCH/ITCH-style binary
gateway and latency harness. Review confirmed a clean pure core and useful binary-gateway/layout
ideas, but the performance claims were narrow (cent-tick fixed-range book, single-node, no
replication/durability) and a flat-array+bitmap layout is not directly applicable to 18-decimal
`Fixed`/configurable ticks. Transferable: binary gateway framing, measurement discipline,
warm/cold separation and realistic replay; rejected/adapted in [`PERFORMANCE.md`](./PERFORMANCE.md).
Its `optimization_notes.md` claimed nine optimizations; the measured review found one layout idea
worth prototyping (per-level buckets; a later bench-only prototype was not adopted and its bench file
was removed after recording results in `PERFORMANCE.md`), several already covered, and traps
(arena allocator regressed single-operation latency 79–88%; response slot pool conflicts with our
in-flight concurrency). Gaps/risks: fixed price-slot assumptions, limited durability/replication,
non-reproducible benchmark claims.

## Part II — wasif-exe/wire

Rust matching engine with a v9 kernel, custom allocator/MPMC queue/SIMD cancel, `wire-exchange`
bookkeeping and a benchmark harness. Review recognized low-level layout ideas but found the
bare-metal allocator/MPMC/SIMD path hard to integrate with our `BTreeMap` + 18-decimal `Fixed` +
Raft/WAL/event model; its cautionary benchmark case reinforced that synthetic single-thread book
numbers do not transfer to fsync-bound end-to-end order entry. Transferable: measurement skepticism,
cache/layout awareness, compact order representation; not adopted: allocator/arena, MPMC queue,
SIMD cancel. Open guardrails live in `PERFORMANCE.md`/TODO (measure first; do not repeat reverted
inline buffers/arena/bucket prototypes without a new measured hypothesis).

## Part III — llc-993/matching-core

Feature-broad Rust engine advertised with multiple order types/API/persistence; review found the
exchange integration used fewer features than advertised, correctness gaps in order-book edge cases
and incomplete/unproven persistence/benchmark claims. Lessons: keep feature breadth tied to
conformance tests; treat a WAL/snapshot "attempt" as unproven until crash/replay evidence exists;
verify advertised features against call sites. No code or layout transferred; relevant risks are
covered by our conformance/replay/WAL tests.

## Part IV — flash1-dev/matching-engine-benchmark (249-engine survey)

Large comparative benchmark of 249 matching engines with a differential harness, consensus oracle,
conformance battery and worst-case methodology; our project appears in the roster. Review adopted
methodology ideas (differential oracle, conformance cases, worst-case/occupancy shapes, explicit
workload definitions) and extracted the competitor field's book-design trade-offs and failure
taxonomy. Key findings: correctness/conservation bugs dominate failures; benchmark shapes (deep
sweeps, deep cancels, sparse/dense levels, wide-swing/flash-crash occupancy) matter more than single
headline throughput; external leaderboards compare different durability/order-type scopes. Our
book replay matrix/occupancy scenarios, apply-path counters and realistic-mix replay implement the
transferable methodology; results are in `PERFORMANCE.md`. Open items/guardrails are in
`ORDER_BOOK_PERFORMANCE_REVIEW.md` and TODO. The per-level/sorted-vector prototypes came from this
comparison; both were measured, not adopted, and their bench files were later removed with
conclusions retained in `PERFORMANCE.md`.

## Part V — ronitgupta138/Apex-Matching-Engine

Readable Java/Spring teaching engine: clear model classes but limited matching semantics,
benchmark scope and claims not supported by code; compilation/local benchmark rerun showed the
Spring test suite was not run and the benchmark shape was narrow. Lessons: use as a teaching
reference for readable domain models, not as a performance proof; keep documentation claims tied to
executable tests/benchmarks. No production change resulted.

## Part VI — zzxscodes/pitlane

Single-commit MIT Rust shared-memory desk: `FanRing`, `ReplicaLog`, `PreTradeGuard`, fail-closed
pre-trade gate, mode-isolated RBAC and disciplined CI/latency setup. Review treated claims as
self-reported due to short history but source-checked three headers; transferable ideas: ordered
pre-trade rule pipeline, fail-closed gating, mode isolation/RBAC, disciplined measurement. It
inspired the planned ordered pre-trade rule pipeline (TODO `#25`) and security/gate discussions,
not a direct code import. Risks: single-commit provenance, limited production evidence.

## Part VII — Binance Spot market-data API: kline updates and historical retrieval

This survey was the contract input for the historical-bar system; the implemented design and measured
evidence are owned by [`HISTORICAL_BARS.md`](./HISTORICAL_BARS.md) (P0/P1 implemented in
`market_data_system/` with TDengine; P2 archive importer/reconciler remains TODO `#17`). The summary
below preserves the survey facts that shaped it.

### 1. Live kline updates (WebSocket Streams)

- Public `!kline_<interval>@<symbol>`/`<symbol>@kline_<interval>` stream emits `k` objects with
  open time `t`, close `T`, symbol `s`, interval `i`, open/high/low/close `o/h/l/c`, volume `v`,
  quote volume `q`, trade count `n`, taker-buy base/quote volumes `V/Q`, closed flag `x`,
  first/last trade id `L/l` (and `B`/`b` ignore fields).
- A bar is published as partial updates during its window and a final update when sealed; the
  `x` flag distinguishes final from live. Clients must handle updates/reconnects and gaps, not
  assume exactly one message per bar. Time is Unix ms, window-aligned.
- Market-data service live/replayed kline payloads follow the Binance shape and add `k.seq`/`k.rev`
  repair provenance; replay of retained bars on subscribe covers quiet markets.

### 2. On-demand history (REST and WebSocket API)

- REST `/api/v3/klines` takes `symbol`, `interval`, optional `startTime`/`endTime`, `limit` (default
  500, max 1000), returns dense arrays `[openTime, open, high, low, close, volume, closeTime,
  quoteVolume, trades, takerBuyBase, takerBuyQuote, ignore]`; empty windows are forward-filled from
  the previous close with zero volume/trades (dense/synthetic, not sparse storage).
- WebSocket API offers the same kline request with request ids/rate limits; error/weight semantics
  and inclusive/exclusive time-window rules matter (`endTime` inclusive; default last N windows).
- Rate limits are request-weight based, with forward-fill and retention boundaries.

### 3. Bulk archive (`data.binance.vision`)

- Monthly and daily ZIP/CHECKSUM archives of trades/klines/agg-trades per symbol/interval with
  published checksum files; archive availability and retention differ by market/interval and can
  lag the live feed; dates/symbols are directory-partitioned; downloads use standard HTTP and can be
  backfilled with exact trade/quote volumes. Archive imports need checksum validation, idempotent
  insert, source reconciliation and audited revisions (P2 work in `HISTORICAL_BARS.md`).

### 4. Bar semantics (survey)

Sparse storage vs dense serving: only traded windows are stored; empty windows are synthesized at
read time by carrying the previous close with zero volume/trades. Exact decimals (never `f64`),
event-time finality (not wall clock), quote volume `q`, trade count `trades`, taker-buy split,
close time `T = open + interval - 1 ms`, window alignment/UTC day boundaries and gap semantics are
part of the API contract.

### 5. Where matchengine-raft differs today

The implemented history system diverges deliberately: TDengine is the system of record with sparse
`bars_1s`/`bars_1m`/`bars_5m` super tables tagged by symbol and exact `DECIMAL(38,18)` text on
write/read; dense answers are synthesized at query time; event-time watermarks seal/finalize
(`sealed_through`, not wall clock); `/klines` returns the Binance dense array with provenance headers
(`X-Bar-Sealed-Through`, `X-Bar-Revision`, `ETag`, `X-Bar-Next`, `X-Bar-Open-Gaps`) and `/bars` is
the native sparse/repair API (`since=` with `410`/`X-Bar-Oldest-Seq`, `409` over open gaps). The
service also adds `k.seq`/`k.rev` on live/replayed klines and an explicit history-health/breaker
surface. Cloud/business specifics (Binance archive URLs, symbol universe) are not hardcoded in the
ledger/engine; the archive importer/reconciler remains open work (`HISTORICAL_BARS.md` P2, TODO
`#17`). The `q`/wire-v8 gap is TODO `#34` (service derives kline `q` from trades until the next wire
break).

### 6. Design implications

Keep TDengine as the system of record (no custom segment catalog); write canonical 18-decimal text
and read `CAST(... AS VARCHAR)` to avoid precision loss; one Lease-guarded writer with a trade spool;
stateless readers query TDengine; sparse storage + dense serving; event-time watermark finality;
gap notices/interval-scoped fail-closed reads; bounded query admission/timeouts; exact checksummed
import/reconciliation later. These implications are realized in `docs/HISTORICAL_BARS.md` and
`market_data_system/src/history/`.

### 7. Recommended shape (historical)

Ingest deterministic engine trades → sparse 1s bars → materialize 1m/5m rollups → derive coarser
intervals at read time via TDengine `INTERVAL`/`FIRST`/`LAST`; `/klines` Binance-compatible dense
array + native `/bars`; archive backfill/import with checksum/idempotency; explicit gaps/repairs;
observability and bounded resources. Current status/measurements: `HISTORICAL_BARS.md`,
`PERFORMANCE.md`, `market_data_system/README.md`.

## Part VIII — Comparison with matchengine-raft (retained verdicts)

- Stronger here: Raft replication/consensus, exact decimal money, deterministic snapshot/WAL
  recovery, sequential event log/idempotency, conformance/replay tests, explicit risk/ledger
  separation, TypeScript terminal/control plane, operational observability.
- Adopted/adapted from external work: measurement discipline (warm/cold, clone/drop outside timer,
  p50/p99, realistic mix, occupancy scenarios), apply-path allocation ceilings, bounded/paged reads,
  binary framing ideas, ordered pre-trade pipeline concept, fail-closed gates, explicit
  gap/readiness contracts.
- Not adopted: arena allocator, response slot pool, per-level bucket/sorted-vector book layouts
  (prototypes measured then removed; sparse/depth/BBO losses; plain-limit-only scope), external
  consensus/product rewrites, block/auction/complex order books for the current stack, speculative
  optimizations without a measured hypothesis.

## Part IX — Consolidated takeaways (condensed)

**Adopt (now implemented or recorded):** realistic/occupancy replay benchmarks; exact allocation
ceilings (`apply_path --check`); warm/cold percentile reporting; bounded read pages/caps; deterministic
conformance/gap tests; fail-closed pre-trade rule concept; dependency-free/operator-friendly UI;
explicit transport/benchmark documentation; exact decimal discipline; differential testing ideas;
archive/backfill checksum/idempotency planning; latency/observability discipline.

**Adapt/evaluate later:** protocol/binary gateway or codecs only if measured; pre-trade rule pipeline
(TODO `#25`); archive/import reconciliation (`#17`); complex-order/combo services as separate
product slices; deeper conformance suites from the 249-engine benchmark where they cover gaps.
Per-project takeaways: llc-993 → feature-vs-code and persistence caution; pitlane → ordered
pre-trade gate/RBAC/CI discipline; Apex → documentation-vs-benchmark caution; Binance → exact
kline/finality/archive/backfill semantics and dense serving.

**Avoid:** benchmark leaderboard adoption without matching scope; arena/slot-pool/allocator traps
already measured; fixed price-slot book assumptions incompatible with 18-decimal `Fixed`; adding
balances/positions to the matching engine; bypassing ledger holds or skipping idempotency; rebuilding
custom time-series storage when TDengine is the system of record; unverified self-reported claims.

**Open follow-ups** live in `TODO.md` (`#17` archive importer/reconciler, `#25` pre-trade pipeline,
`#34` bar quote volume/wire v8, `#27` deferred perf experiments, `#15` observability); benchmark
methodology/results stay in `PERFORMANCE.md`. The original references list (GitHub repos/docs for
the six engines and Binance API/archive docs) is retained in git history
(`git log -- docs/THIRD_PARTY_INVESTIGATION.md`).
