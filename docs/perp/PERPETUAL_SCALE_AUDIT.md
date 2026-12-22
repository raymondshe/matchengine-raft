# Perpetual design scale audit — thousands of symbols, ~1M positions

**Status:** audit of [`PERPETUAL_DESIGN.md`](./PERPETUAL_DESIGN.md), 2026-12-05.

> **Shared ledger design (2026-12-09):** the storage, cell-routing and migration contract shared by
> the spot and perpetual ledgers is [`LEDGER_SCALE_DESIGN.md`](../LEDGER_SCALE_DESIGN.md); it is
> accepted and its implementation is deferred. This audit remains the perp-specific scale/risk
> evidence (positions, margin, mark, funding and liquidation).

> **V1 capacity budget published (2026-12-22, `#46a`):** the per-cell positions/accounts/memory/
> snapshot/latency/retention/read/worker budgets and the 80% split trigger are published in
> [`PERPETUAL_CAPACITY_BUDGET.md`](./PERPETUAL_CAPACITY_BUDGET.md); the signed-off product contract
> is [`PERPETUAL_V1_CONTRACT.md`](./PERPETUAL_V1_CONTRACT.md) (`perp-v1.0`). The findings below
> remain the audit evidence and history; V1 fixes the one-cell 1M-position envelope, defers the
> remaining user-range migration/router journal pieces with `#43e`, keeps 100k fills/s as a
> multi-host validation target (`#10`), and keeps D19 portfolio margin and compliance deferred.

**Scenario:** 1,000–5,000 perp symbols, ~1,000,000 open positions, 1–100 user-range
perp-ledger cells, 1 s mark checkpoints (the draft at audit time; since replaced by an off-ledger
mark, decision-only mark commands and an optional 60 s checkpoint), 8 h funding, a 100k fills/s
per-cell target. The numbers are estimates to be measured; the point is to expose where the
current design does not fit.

---

## 1. Verdict

The domain boundary is sound: separate perp ledger, perp collateral + positions + risk in one
Raft group, spot ledger untouched, user-range sharding. At the stated scale, however, the draft
has three **P0** defects and a set of **P1** sizing gaps, including a snapshot-churn issue that
only appears when 1,000 targets each produce their own entry:

1. **The liquidation risk index is global and keyed by price.** A mark update for one instrument
   would scan every position in the cell. With 1,000 symbols and 1M positions this is
   `1,000 × 1M` comparisons per second. It must be per-instrument.
2. **User-range cells have no event router.** An engine event stream is per symbol and carries no
   user/cell id. Every perp cell would otherwise consume every symbol's stream and filter it.
   Cross-cell fills (the common case once there are several user cells) also need an explicit
   two-posting/clearing protocol. The draft mentions the postings but not the router or the fill
   completeness contract.
3. **A 1 s batched mark checkpoint is still too much WAL at thousands of symbols.** 1,000 marks
   × ~60 bytes × 1/s is ~5.2 GB/day per voter (~15.5 GB/day across three voters), and snapshots
   only purge the log periodically; 10,000 symbols is ~52 GB/day/voter. The draft fixed the
   per-tick mistake but the checkpoint cadence/transport still does not scale. Marks should be
   carried by the state-changing commands that use them, with only a coarse audit checkpoint.

The 1M-position memory/snapshot estimate in the draft (~100–200 MB) is also optimistic; a
position plus map/risk-index/account overhead is more like 400–800 MB per cell, and the current
256 MiB snapshot cap may be exceeded.

---

## 2. Workload model

| Quantity | Assumption used here | Notes |
|---|---:|---|
| Symbols | 1,000–5,000 | Each has its own engine Raft group, market-data stream, instrument spec, mark. |
| Open positions | 1,000,000 | Not accounts; one user may hold several instruments. |
| Positions per position cell | 1M (one cell) / 100k (10 user cells) | User-range sharding. |
| Fills | 100k/s per cell target | 2 position updates per fill; 200k map updates/s before fees/funding. |
| Marks | 1/s per instrument in draft | Batched per cell per second. |
| Funding | 8h | 1M position settlements per interval if fully swept. |
| Orders | 100k/s equivalent | Pages of 1,000 events → ~100 entries/s. |
| User-range cells | 1 initially; 10 at scale | Cross-cell fill probability `(N-1)/N` ≈ 90% at 10 cells. |
| Ledger voters | 3 or 5 | Every append/ snapshot replicated. |

---

## 3. Findings

### P0-1 — Global risk index scans every position on every mark

**Draft:** `risk_index: BTreeMap<RiskKey, RiskEntry>` with the key described as “liquidation
price.” If the key is `(liquidation_price, user, instrument)`, a mark tick for instrument X must
scan the whole map and filter X; with 1M positions and 1,000 instruments this is ~1B comparisons
per mark round.

**Required change:** `FxHashMap<InstrumentId, BTreeMap<LiquidationKey, Vec<...>>>`, or a single
`BTreeMap<(InstrumentId, Fixed), ...>` with a per-instrument range query. A mark tick then costs
`O(liquidatable + log n_instrument)`. Keep a per-instrument count and lazy deletion for closed
positions. Long and short sides use the correct range (`mark <= liq` for longs, `mark >= liq` for
shorts).

**Impact if unchanged:** liquidation scanning becomes the dominant CPU cost and mark checkpoints
stall the apply loop.

### P0-2 — No event router for user-range cells; cross-cell fills are undefined

**Draft:** a perp ingestor applies `ApplyPerpEvents` to the perp ledger, but `MatchEvent` carries
`order_sequence`/`counterparty_sequence`, not a user, cell or engine client tag. With one cell,
one ingestor can own all streams. With N user-range cells, a symbol's event stream contains orders
for every cell. If every cell consumes every stream, the fan-out is `symbols × cells`; if cells
filter, each still reads the full global stream.

**Required change:** choose one:

- **One cell for v1** (recommended initially): no routing by cell; a **multi-target ingestor**
  consumes all symbol streams into the one perp ledger.
- **Sequence→cell router** when sharding: the perp dispatcher records `(target, engine_sequence) →
  (order_id, cell)` at bind; a router consumes each symbol stream once and forwards each event to
  the owning cell(s). A cross-cell fill becomes two idempotent postings against per-cell clearing
  accounts, with a completion/reconciliation record; it is no longer one Raft entry.
- **Engine event tag**: add a user/cell tag to `Order`/`MatchEvent` so the stream is self-routing.
  This is an engine wire/snapshot change and should be decided explicitly.

The design must also state the **cross-cell fill completeness contract**: both postings are
eventually applied, the clearing account absorbs the interval, and a missing posting alerts and
blocks close-only/risk-increasing entry for the affected order. At 10 cells, ~90% of fills are
cross-cell, so this is the hot path, not an edge case.

### P0-3 — 1 s batched marks still overrun the WAL at 1,000+ symbols

**Draft:** one `SetMarkPrices` batch per cell per second. A MarkPoint is ~48–64 bytes on the wire;
1,000 symbols × 64 B × 86,400 s ≈ **5.5 GB/day per voter**. A 100k-log snapshot interval (at 1
entry/s) is ~28 h, so the WAL can hold ~6 GB before purge. At 10,000 symbols it is ~55 GB/day/voter.
This is not “small” once thousands of symbols are active, especially when fills are light.

**Required change:** keep the live mark **off-ledger** and carry it only where a risk decision
changes state:

- `PlacePerpIntent` and `ApplyPerpEvents` carry **no mark**. A fill is determined by fill
  price/volume/fees; initial margin uses the order price/leverage; the gateway/risk service
  enforces the live-mark price band. The ledger's last checkpoint is a backstop, not a per-order
  input.
- `StartLiquidation`, `TriggerPerpConditional` and `AdlDecision` carry `(decision_id,
  position_seq/order_seq, mark_epoch, mark, evidence)`. This is the durable record of the decision;
  a stale sequence or epoch is rejected and the worker re-reads. A mark tick is never a command.
- `SettleFundingChunk` carries the price-weighted funding index; no mark field is needed.
- An **optional coarse checkpoint** (e.g., every 60 s) covers restart/read freshness and a
  backstop check; it is not a feed and can be disabled if every read path supplies a live mark.
- High-frequency marks go to public market data and the risk worker. The ledger never orders mark
  ticks; only decision commands are ordered against fills.
- If the workload is only a few hundred symbols, a 1 s mark batch is still available as a measured
  fallback, but it is not the default for "thousands."

**Impact if unchanged:** every order/fill carries mark bytes and the mark still has no
meaningful order with fills; at 100k orders/s a 60 B mark is ~518 GB/day/voter of avoidable WAL.

### P1-1 — 1M-position memory and snapshot exceed the draft estimate and the 256 MiB cap

A `Position` is 128 bytes on the current build before map overhead. `FxHashMap` load
factor/allocator overhead and the risk-index/account rows add materially:

| Component | Estimate at 1M positions/users |
|---|---:|
| Position structs | ~122 MB |
| `FxHashMap` position overhead | ~100–200 MB |
| Risk index (per instrument + entries) | ~50–100 MB |
| Perp accounts (1M users × 2 buckets) | ~80–160 MB |
| Orders/outbox/terminal retention | variable; can exceed positions if not pruned |
| Canonical snapshot + encode buffers | 1.5–3× live state peak |
| **Per-voter planning budget** | **1–3 GB**, not 100–200 MB |

The 1M-position benchmark measured a **1.04 GiB whole-process peak** (figure includes the
canonical fixture, restored state and bench harness); its snapshot body is **49.6 MiB**. The
recommended planning values are **1.0–1.25 KiB per open position** and **0.2–0.3 KiB per perp
account row** (see [`LEDGER_SCALE_DESIGN.md`](../LEDGER_SCALE_DESIGN.md#23-recommended-sizing-units)),
so 1M positions + 1M accounts is ~1.3 GiB before orders/conditionals.

The ledger's gRPC snapshot receive cap is **256 MiB** (`ledger/src/network/grpc.rs`). A
1M-position perp snapshot can exceed it; the new perp service can raise its own cap, but install
time/memory and 3-voter disk cost still matter. The draft's “100–200 bytes/position, 100–200 MB”
is too optimistic.

**Required change:** publish a per-cell capacity budget (positions, accounts, bytes, snapshot
size), use COW/incremental snapshots, support a larger snapshot cap/config, and either:
- keep one cell only after a 1M-position benchmark proves memory/snapshot fit, or
- shard to user cells of ~100k positions (snapshot ~50–100 MB) and pay the cross-cell fill cost.

Also prune/archive terminal positions and orders; otherwise 1M open positions plus history is
unbounded.

### P1-1b — Per-target entries drive snapshot churn at 1,000 targets

If the perp ingestor applies one `ApplyPerpEvents` entry per engine target per page, 1,000 targets
at 1 page/s is 1,000 entries/s. The ledger's 100k-entry snapshot policy then fires every ~100 s,
and a 1–3 GB snapshot at that cadence is 36–108 GB/h/voter of snapshot writes — independent of the
fill bytes. This is not solved by batching events *within* a target.

**Required change:** coalesce pages **across targets** into one `ApplyPerpEvents` entry per flush
(bounded by events/bytes), and use a time/byte-based snapshot policy with incremental/COW
snapshots. See §4.4.

### P1-2 — Funding a 1M-position cell cannot be one command

**Draft:** `SettleFunding { instrument, funding_index, timestamp }` books the zero-sum transfer.
If a symbol has ~1M positions, one command/entry iterates them all; the entry is huge, the apply
hold time is long, and the whole cell stalls.

**Required change:** settle funding in bounded chunks by instrument and user range/position
batch; each chunk is idempotent by `(instrument, funding_epoch, chunk_id)`. Use the cumulative
index for accrual between settlements, and advance each position's `last_settled_index` at chunk
settlement. Cap the number of postings per entry and make the sweep resumable after a leader
change.

### P1-3 — Liquidation bursts need a budget and batching

A mark crash can put tens of thousands of positions on the liquidatable side. The draft has
partial/full liquidation and insurance/ADL, but no throughput bound. Each liquidation currently
implies a risk-index pop, a `StartLiquidation` command, an outbox record, a dispatcher engine
order, fills and position updates. At 1M positions this can saturate the perp ledger, the
dispatcher and the engine simultaneously.

**Required change:** a liquidation budget (positions/commands per second per cell), prioritized
liquidation batching through the engine `Batch` path, a bounded outbox queue, and a defined
fallback (insurance/ADL) when the budget is exceeded. Test a mass-liquidation drill at 1M
positions; measure queue depth, age and shortfall.

**Update 2026-12-07:** the engine-order ADL/backstop auction and a 100,000-position drill are
landed (`PERP_SLO_CHECK=1 cargo bench --bench positions -- --check`); the mixed drill accepts
50,000 auction decisions plus 50,000 ADL orders in ~0.24 s (p99 ~12 µs) and the all-long drill
accepts 100,000 decisions in ~0.25 s (p99 ~6 µs) on the development host. A 1M-position drill and
the per-cell queue-age budget remain open.

### P1-4 — Multi-symbol ingestion, oracle and control-plane fan-out

- The existing ingestor is one target per worker. A perp cell with 1,000 symbols needs 1,000
  cursors/streams; one process per symbol would be 1,000 Deployments. The draft’s singular
  “perp ingestor” must become a **multi-target, coalescing ingestor** with one cursor per target
  and bounded concurrency, and the perp dispatcher needs the same per-target lanes instead of one
  process per engine target.
- The oracle service computes marks for 1,000–5,000 symbols from multiple sources. It must be
  sharded by symbol group and publish one batch/epoch per cell; a single process/source loop is a
  bottleneck.

**Update 2026-12-08:** #46p landed the multi-target isolation: each target has its own tick loop
behind a shared `--max-inflight` semaphore, router pages honor up to 1,000 events, independent
cells apply with `--cell-concurrency` (default 16), and `bindings_page` carries the replicated
binding watermark for local-map pruning. The 100-target × 500-event routing fixture reports
sub-millisecond p99 (about 0.3–0.4 ms) at both 1 and 10 cells, and a 250 ms stalled target does not
delay later targets. Per-cell queue-age budgets and oracle sharding remain open.
- The perp outbox needs a per-target claimable index (like the spot ledger's pending page), not a
  global scan: 1,000 targets × thousands of pending records cannot be filtered per dispatch loop.
- The control plane already designs for ~2,000 symbols/8,000 processes/100 packed shards, but
  that scale has not been tested (#24). A perp deployment with 1,000 symbols adds 1,000 engine
  groups, market-data streams and status objects. Define the supported ceiling and test it.

### P1-5 — Terminal retention

The perp ledger retains positions, orders, outbox records and funding history. If closed
positions and terminal orders are never pruned, a 1M-position live set becomes a multi-million
row snapshot. The spot ledger already has this problem (#41e/#43a). The perp ledger must define:
open-state retention, terminal-order retention (TTL/compaction), funding history in the
projection/archive, and snapshot/tombstone migration from v1.

**Update 2026-12-07:** terminal orders, conditionals and bridge transfers are capped at 100,000
each; pruning drops client keys, engine-sequence bindings and outbox records/leases, and the
highest pruned sequence is persisted as the snapshot v7 `terminal_watermark` (v6 snapshots load
and prune on open). Seen-fill dedupe is a 262,144-event ring plus a cursor skip, and pending
outbox records are indexed per target. The retention bench retains 100k orders and 262k fill keys
from a 1M/1M fixture and encodes 11.4 MiB; a 100k pending page claims in ~24 µs. Closed positions
and funding history still need a separate projection/retention policy.

### P1-6 — Per-user reads scan the whole cell

**Draft:** positions are keyed `(user, instrument)` and orders by `OrderId`; `GetPositions(user)` and
`GetOpenOrders(user)` have no per-user index, so one desk poll scans the 1M-position set (and the
order set). At 1M positions and many pollers this is worse than the mark scan.

**Required change:** maintain **both** a per-user index (nested positions or a user→instruments
map) and a per-instrument ordered user index for funding/mark sweeps; nesting only by user makes a
single-instrument funding sweep scan all 1M positions, and a flat `(user, instrument)` map makes
both per-user and per-instrument reads scan. Add a per-user open-order index and remove terminal
entries. `GetPositions(user)` must cost O(positions for that user), and a funding chunk must cost
O(positions in its key range), not O(cell).

**Update 2026-12-07:** the per-user position side landed as a derived
`BTreeSet<(user, instrument)>`; `positions_view` is now a range scan (10.5 ms → ~3 µs on the 1M
fixture). The per-instrument funding index already existed. Per-user conditional/transfer indexes
and the open-order index remain.

### P2-1 — One-cell vs sharding conclusion

At 1M positions, **one perp cell is still the right v1 choice** if the memory/snapshot budget is
fixed and a 1M-position benchmark passes. It preserves atomic fills and avoids the event router
and 90% cross-cell fill cost. User-range cells are the scale-out step once a single cell’s apply
rate, snapshot size or memory exceeds the budget; at 10 cells cross-cell fills dominate, so the
router and two-posting protocol are launch-critical for that step, not optional.

Per-symbol sharding (isolated margin only) gives atomic same-symbol fills and self-routing streams,
but splits a user's collateral/positions and blocks cross margin. It is the fallback if
user-range cross-cell fills prove too expensive for isolated v1; it is not compatible with
future cross margin.

### P2-2 — Risk/read queries and aggregates

Maintain incremental open interest, margin, insurance and position counts per instrument/cell;
do not scan 1M positions for dashboards. `GetPositions(user)` is keyed; risk/liquidation queries
use the per-instrument index. A full-cell risk snapshot should be a bounded page, not a clone.

**Implemented (2026-12-07):** per-user conditionals and bridge transfers use derived newest-first
indexes, and `GetUserState` returns account, positions, conditionals, transfers, mark and risk under
one state lock. At 1M positions a user-state read measures sub-3 µs warm and 100 sequential polls ~70-90 µs.

**Update (2026-12-15, #46g read budgets):** every perp read RPC now acquires a per-cell permit
charged by its bounded page (`1 + ceil(limit / 64)` units) against configurable concurrent-request
(default 256), weighted in-flight-unit (default 4,096) and one-second rate (default 100,000 units)
limits; excess reads fail with `RESOURCE_EXHAUSTED` and a retry hint instead of queueing on the
state lock, and the counters are exported as `perp_read_budget_*`. `bindings_page` binary-seeks
the retained binding log, `triggerable` falls back to a lazy bounded page when a mark crosses more
than the scan allowance, bridge complete/failed/all pages merge creation-ordered derived indexes,
and console position/order pages use derived indexes. The limits are rendered per cell through
`PerpLedgerService.spec.readBudget`; the BFF maps exhaustion to HTTP `429 perp_read_budget`.

---

## 4. Capacity model

### 4.1 One cell vs ten user cells

| Metric | 1 cell | 10 user-range cells |
|---|---:|---:|
| Positions/cell | 1,000,000 | 100,000 |
| Position/account/risk memory | ~1–3 GB | ~100–300 MB |
| Snapshot (canonical) | likely >256 MiB cap | ~50–100 MB |
| Cross-cell fills | 0% | ~90% |
| Event routing | multi-target ingestor | router + two postings |
| Fill atomicity | one Raft entry | two postings + clearing |
| Mark/checkpoint WAL | 1 batch/s (still 5.5 GB/day at 1k symbols) | 10 batches/s if per-cell, 55 GB/day unless decision-only/off-ledger |
| Operational complexity | one group | 10 groups + router + reconciliation |

The table is the core trade-off. Sharding reduces per-cell memory/snapshot but makes the common
fill a cross-cell operation and multiplies mark/checkpoint traffic. **Do not shard on day one
merely for 1M positions**; benchmark one cell first, and if it fails, shard with the router
protocol and decision-only marks.

### 4.2 Mark WAL budget (draft vs recommended)

| Transport | 1,000 symbols | 10,000 symbols |
|---|---:|---:|
| Per-tick per-instrument entries (rejected) | 1,000 entries/s; ~5.5 GB/day | 10,000 entries/s; ~55 GB/day |
| 1 s batched checkpoint (draft) | 1 entry/s; ~5.5 GB/day | 1 entry/s; ~55 GB/day |
| 60 s audit checkpoint | 1 entry/60 s; ~90 MB/day | 1 entry/60 s; ~0.9 GB/day |
| Off-ledger mark + decision-only + 60 s checkpoint | **0** on normal orders/fills; liquidation/trigger/ADL marks rare; checkpoint ~90 MB/day | same |

The **entry rate** is fine for a 1 s batch, but the **WAL volume** is not once the symbol count
grows. The stronger fix is to keep the mark off-ledger: normal placements/fills carry **zero** mark
bytes, only risk/trigger decisions carry the mark they used, and the optional 60 s checkpoint is
the only recurring mark write.

### 4.3 Apply budget

At 100k fills/s and two position updates per fill, the perp ledger must do 200k position-map
updates/s plus fees, risk-index updates and occasional funding/liquidation. This is a target, not
a proven rate. The spot ledger measured 155k *intents*/s with batching/group commit; a perp fill
applies more state per event. Benchmark before committing to a one-cell 100k fills/s claim.

### 4.4 WAL bytes and snapshot churn (the other scaling axis)

Entries/s is not the only budget; at high fill rates the **bytes** and snapshot cadence dominate.

| Quantity | Estimate |
|---|---:|
| `MatchEvent`/page payload | ~80–150 B per fill event |
| 100k fills/s WAL | ~8–15 MB/s, ~0.7–1.3 TB/day/voter |
| 3-voter replication | ~2–4 TB/day total |
| 1M-position canonical snapshot | ~1–3 GB/voter |
| 1,000 targets × 1 entry/s, 100k-entry policy | snapshot every ~100 s |
| Snapshot write at 100 s cadence | ~36–108 GB/h/voter |
| Cross-target coalescing (10 pages/entry) | ~100 entries/s, snapshot every ~17 min (still 3.6–10.8 GB/h) |
| Time/byte policy (30–60 min) | ~1–6 GB/h/voter |

Consequences:

- **Coalesce pages across targets** into one `ApplyPerpEvents` entry; one entry per target makes
  the snapshot policy fire every ~100 s at 1,000 targets.
- **Use a time/byte-based snapshot policy**, not only the ledger's 100k-entry count, and make
  snapshots incremental/COW; a 1–3 GB snapshot every few minutes is not operable.
- **Measure disk write endurance**, not just apply CPU. At 100k fills/s the fill bytes dominate;
  normal fills carry no mark. The mark concern was about idle-symbol timer traffic, not the
  active-fill path.
- **Provision WAL capacity for the snapshot interval:** at 10 MB/s, a 30–60 min interval retains
  ~18–36 GB before purge (per voter); alert on WAL bytes and purge lag, not only entry counts.
- The same math applies to order intents and outbox records; bound terminal retention or the
  snapshot grows without bound.

The 100k fills/s target therefore has two independent budgets: apply CPU (200k position updates/s)
and WAL/snapshot throughput (TB/day). Both must be measured before one cell is declared sufficient.

---

## 5. Required changes to the design

1. **Per-instrument risk index** in the state and mark/liquidation scan. Never a global
   price-keyed BTreeMap.
2. **Perp event router** or one-cell v1 with a multi-target ingestor; define sequence→cell mapping
   and cross-cell fill completeness/ clearing before enabling user-range sharding.
3. **Off-ledger mark + decision-only mark commands + optional coarse checkpoint** as the default at
   thousands of symbols; normal placements/fills write zero mark bytes, and 1 s batched
   checkpoints are only a measured small-scale fallback. D20 recommendation updated.
4. **Capacity/snapshot budget**: per-cell positions/bytes/snapshot, larger snapshot cap,
   COW/incremental snapshots, a time/byte-based snapshot policy, cross-target page coalescing, and
   terminal retention/pruning; one cell only after a 1M-position benchmark.
5. **Chunked, resumable funding**; never one 1M-position `SettleFunding` entry.
6. **Liquidation budget/queue/batching** and a mass-liquidation drill.
7. **Multi-target coalescing ingestor and dispatcher lanes** (pages from many targets in one
   `ApplyPerpEvents` entry), sharded oracle, control-plane scale test.
8. **Incremental aggregates** for open interest/margin/position counts.

---

## 6. Acceptance tests for this scenario

- 1M open positions in one cell: memory, snapshot build/install, restart, apply p50/p99.
- Same with 10 user cells: router fan-out, cross-cell fill completeness, clearing reconciliation,
  cross-cell liquidation.
- 1,000 symbols: multi-target ingestor and dispatcher throughput, decision-mark overhead,
  oracle sharding, control-plane status churn.
- 100k fills/s: apply CPU, WAL bytes, snapshot frequency, mark/funding/liquidation interference.
- Mark WAL A/B: 1 s batch vs off-ledger/decision-only + 60 s checkpoint; record entries/s, bytes/day,
  snapshot size, restart time.
- Formula conformance: reproduce the published Binance/OKX/Bybit mark and funding examples for a
  fixture (median components, `8/N` normalization, cap/clamp) to the documented precision; do not
  rely on prose alone.
- Decision replay: liquidation/TP-SL/ADL decisions replay to the same state after restart;
  duplicate `decision_id`s are ignored, stale `position_seq`/`order_seq` decisions are rejected, and
  normal fills/placements write no mark bytes.
- Funding sweep: 1M positions in bounded chunks; resumability across leader kill.
- Mass liquidation: 10k–100k liquidatable positions; queue age, engine/dispatcher throughput,
  insurance/ADL fallback.
- Retention: closed positions/orders pruned without breaking idempotency/reconciliation.

---

## 7. Decisions affected

- **D11 (user-range sharding):** still the model, but one cell is the v1 default at 1M positions;
  enable user cells only after the one-cell benchmark fails, and only with the event router and
  cross-cell fill protocol.
- **D20 (mark transport):** mark is an off-ledger risk input; normal fills/placements carry no mark;
  risk/trigger decisions carry the mark they used, plus an optional coarse checkpoint; 1 s
  batching is a small-scale fallback.
- **D21 (event routing/cross-cell fills):** add an explicit decision for the sequence→cell router,
  the engine event tag alternative, the two-posting/clearing protocol and the one-cell fallback.
- **D8/D17 (insurance scope):** at 1,000 symbols, per-instrument funds are too thin; the design
  uses grouped `InsurancePoolId` pools. This matches Binance/Bybit/dYdX practice.
- **D19 (cross-product margin):** the competitive review in
  [`PERPETUAL_INDUSTRY_NOTES.md`](./PERPETUAL_INDUSTRY_NOTES.md) shows every major venue offers
  cross/portfolio margin. It is the main competitive gap of the separate perp ledger and should be
  decided before pro/market-maker launch.

---

## 8. Disposition (2026-12-05)

The audit findings are folded into [`PERPETUAL_DESIGN.md`](./PERPETUAL_DESIGN.md):

| Finding | Design change |
|---|---|
| P0-1 global risk index | §7.1/§7.4 use `FxHashMap<InstrumentId, BTreeMap<RiskKey, RiskEntry>>`; a mark scan is per instrument and per liquidatable side. |
| P0-2 event routing/cross-cell fills | §6.5.2 and D21 define one cell + a multi-target coalescing ingestor, and a dispatcher `(target, sequence)→cell` router with two idempotent postings, a clearing account and a completeness/close-only contract when sharded. |
| P0-3 1 s mark WAL volume | §6.4.1/§6.4.2 and D20 keep the live mark off-ledger: normal placements/fills carry **zero** mark bytes; only risk/trigger decisions (`StartLiquidation`, `TriggerPerpConditional`, `AdlDecision`) carry the mark/sequence they used, plus an optional 60 s `SetMarkCheckpoint`; the 1 s batch is a measured small-scale fallback. |
| P1-1 memory/snapshot | §7.1/§7.4 publish a 1–3 GB/voter planning budget at 1M positions, a configurable snapshot cap above 256 MiB, COW/incremental snapshots, terminal retention, or ~100k-position user cells; §7.4 adds a time/byte-based snapshot policy. |
| P1-1b snapshot churn / entry rate | §7.2/§7.4/§8.3 coalesce pages across targets into one `ApplyPerpEvents` entry; one entry per target would fire a 1–3 GB snapshot every ~100 s at 1,000 targets. |
| P1-2 funding | §6.4/§7.2/§7.4 replace one `SettleFunding` with bounded, resumable `BeginFundingSweep`/`SettleFundingChunk`/`EndFundingSweep`. |
| P1-3 liquidation burst | §7.4 and workstream 9 add a per-cell liquidation budget, batched engine orders, a bounded outbox and a mass-liquidation drill. |
| P1-4 multi-symbol fan-out | §8.3/§8.4 and workstreams 4/7/11 require a multi-target coalescing ingestor, sharded oracle loops and a supported symbol/cell ceiling. |
| P1-5 retention | §7.1/§7.4 and workstreams 5/12 require terminal-order/position retention and evidence from the 1M-position benchmark. |
| P1-6 per-user/per-instrument scans | §7.1 adds a user→instrument position map plus an ordered instrument→users index for funding sweeps, and a per-user open-order index; §7.4 requires keyed/paged reads. |
| P2 aggregates | §7.1 adds incremental position counts/aggregates rather than full scans. |

The scale matrix in §6 remains the acceptance plan; the numbers in this document are estimates to
be measured, not proven capacities.
