# Perpetual ledger V1 capacity budget

**Status:** published 2026-12-22 as part of `#46a` (signed off for V1; contract spec
[`perp-v1.0`](./PERPETUAL_V1_CONTRACT.md)).
**Scope:** one active perpetual-ledger cell (one OpenRaft group; 3 or 5 voters) and its stateless
dispatcher/ingestor/mark/funding/liquidator/bridge/BFF workers. Spot, options and delivery ledgers
have their own budgets.
**Basis:** single-host Apple-silicon release-bench evidence, the 1M-position bench
([`perp_ledger/benches/positions.rs`](../../perp_ledger/benches/positions.rs)), the scale audit
([`PERPETUAL_SCALE_AUDIT.md`](./PERPETUAL_SCALE_AUDIT.md)) and the shared cell model
([`docs/LEDGER_SCALE_DESIGN.md`](../LEDGER_SCALE_DESIGN.md)). Vendor/hardware differences are
covered by re-running the published benches on deployment hardware.

## V1 per-cell envelope

| Dimension | V1 budget / limit | Basis and measured evidence | 80% trigger / action |
|---|---|---|---|
| Open positions | **1,000,000** per cell | Canonical 1M-position fixture: 128 B/position, **49.6 MiB** snapshot body, ~66 ms single clone, ~190 ms encode, ~301 ms restore/index rebuild; whole-process bench peak **1.04 GiB** | 800,000 positions: stop new listings in the cell and plan a user-range split |
| Collateral account rows | **1,000,000 funded users** (USDT only; 2 bucket rows per user) | USDT-only V1; planning **0.2–0.3 KiB per account row**; 1M positions + 1M accounts estimated **~1.35 GiB** live heap | 800,000 funded users: stop growth / split |
| Live heap per voter | **≤ 3,500 MiB** | Shared cell envelope; measured 1M-position fixture 1.04 GiB peak; add accounts/orders/conditionals by the sizing units below | 80% of 3.5 GiB: split required; alert on RSS |
| Snapshot body | **≤ 256 MiB** configured `--max-snapshot-bytes` (default) | 1M-position body 49.6 MiB; cap is per-voter receive/install bound and is rendered by `PerpLedgerService` | 80% of cap (204.8 MiB) or snapshot > 30 min old / overlapping applies: split or lower retention |
| Restart / recovery | **≤ 5 s** per voter | Shared cell envelope; 1M-position index restore/replay measured in the hundreds of ms on the bench fixture | alert when restart > 5 s or WAL replay exceeds 30 s |
| Fill apply latency (position/margin core) | **p99 < 10 µs/fill** (entry-level target) | 1M-position bench: fill apply **p50 ~0.75–0.79 µs, p99 ~1.1–1.6 µs**; 10k-position funding chunk **5.18–7.6 ms** | alert/split before sustained production p99 crosses 10 µs or positions cross 80% |
| Liquidation burst | **decision p99 ≤ 50 µs** and **100k-position auction drain ≤ 2 s** per cell | `PERP_SLO_CHECK=1 cargo bench --bench positions -- --check`: 100k decisions drain ~235–254 ms; mixed 50k auction + 50k ADL p99 ~11–18 µs; all-long p99 ~6 µs | SLO failure blocks scale-out; keep explicit worker `--budget`/`--cell-budget`/`--notional-budget` caps |
| Read latency / budget | Point/per-user reads indexed and bounded; defaults **256 concurrent reads**, **4,096 in-flight units**, **100,000 units/s** | At 1M positions `positions_view` ~2 µs, `user_state_view` sub-3 µs warm, 100 sequential polls ~70–90 µs; read-budget bench point permit ~40.6 ns; page cost `1 + ceil(limit/64)` | sustained `RESOURCE_EXHAUSTED` / `429 perp_read_budget` means add cells or reduce polling |
| Funding sweep | **10,000 positions per `SettleFundingChunk`** (server clamp 1..=10,000) | Measured 10k chunk 5.18–7.6 ms; 1M positions = ~100 idempotent chunks per epoch | alert on unfinished sweep / stale epoch; 1M-position resumable sweep drill remains a pre-GA gate |
| Mark / checkpoint WAL | **0 mark bytes** on normal placements/fills; optional coarse checkpoint, default ~60 s | Decisions carry `mark_epoch`/`mark`/`position_seq`; 60 s checkpoint at 1,000 instruments is ~90 MB/day/voter versus ~5.5 GB/day for 1 s batched mark entries | alert on checkpoint write rate > 1 batch/min or WAL byte growth; no mark tick stream |
| WAL / snapshot churn | Default append cap **8 MiB**; snapshot policy **100k logs** and **30 min** timer | Scale-audit estimate at 100k fills/s: ~8–15 MB/s, ~0.7–1.3 TB/day/voter (2–4 TB/day across 3 voters), 30–60 min retention ~18–36 GB/voter; measured single-host 1M-position bench is not a sustained 100k fills/s run | provision WAL ≥ 36 GB/voter at max retention; alert on WAL bytes, purge lag, and snapshot cadence |
| Retained state | Terminal orders **100,000**, terminal conditionals **100,000**, terminal bridge transfers **100,000**, decisions **65,536**, seen-fill ring **262,144**, router bindings **1,000,000** | Enforced constants in `perp_ledger/src/state.rs`; retention bench on 1M fixture | alert at 80% of any cap; archive/compact rather than raise the cap without re-measuring snapshot |
| Order / outbox throughput | Per-entry `Batch` up to **128** engine/ledger commands; claim page 1..=4,096 records | Dispatcher coalesces per target; multi-target ingestor uses `--max-inflight` (default 256) and router cell concurrency 16; 100-target × 500-event router p99 ~0.3–0.4 ms | keep one active dispatcher per target set and drain outbox; a stalled target does not consume the whole slot budget |

### Sizing formulas

Use these first-order **live-heap** planning values; they include map/index/allocator overhead, not
just record size:

```text
perp_live ≈ positions × 1.1 KiB
          + collateral_account_rows × 0.25 KiB
          + open_orders × 0.9 KiB
          + conditionals/decisions/risk-index overhead
          + retained router bindings and bridge records

snapshot  ≈ 0.05 KiB per open position (49.6 MiB at 1M) plus accounts/orders/conditionals
```

The measured 1M-position fixture has one instrument and only the two bench orders, so a cell with
1M positions, 1M accounts and large open-order books must be re-measured before going above the
published 3.5 GiB planning envelope.

## Capacity gates and split trigger

1. **Envelope gate:** any dimension at 80% (`800,000` open positions or funded users, 2.8 GiB
   live heap, 204.8 MiB snapshot, 80% of a retention cap) freezes new listing/growth for the cell
   and requires a split plan.
2. **Scale-out contract:** the shared user-range design (`docs/LEDGER_USER_SHARDING_DESIGN.md`,
   D11/D21) defines the target split/migration and cross-cell clearing contract. The static
   two-shard spot/perp slice landed with `#43e`; the remaining router journal/migration/fencing
   pieces are deferred with that design and are **not** a reason to add a second active writer
   before the envelope trigger.
3. **Unverified target:** `100,000 fills/s per cell` remains a design/scaling target, not a V1
   single-host capacity guarantee. Before sizing beyond one cell or claiming that rate, run the
   public benchmarks on deployment hardware and add the multi-host/fabric evidence tracked under
   `#10`; keep 1M positions per cell as the measured V1 ceiling until then.
4. **Re-measure on hardware changes:** run `cargo bench --bench positions` and
   `cargo bench --bench read_budget` (perp ledger), plus `cargo bench --manifest-path
   ledger/Cargo.toml --bench wire` for the shared envelope, on deployment hardware before raising
   any budget. `PERP_SLO_CHECK=1 cargo bench --bench positions -- --check` is the release gate for
   the liquidation SLO; CI uses the looser runner ceiling (`100 µs` / `10 s`) while the published
   development-host SLO is `50 µs` / `2 s`.

## Worker and read-budget defaults

- `perp-ledger --max-inflight-reads` (default **256**), `--max-inflight-read-units` (default
  **4,096**), `--read-units-per-sec` (default **100,000**); each `0` disables its rejection check
  while counters remain. Rendered by `PerpLedgerService.spec.readBudget`; BFF maps exhaustion to
  HTTP `429 perp_read_budget` with `retry-after-ms`.
- `perp-funding --chunk` (default **10,000**, clamp 1..=10,000); `perp-liquidator --budget` (default
  **32** per instrument), `--cell-budget`/`--notional-budget` (default disabled; set explicit
  production caps), `--target-health` default **1.25**, `--max-fraction` default **1.0**.
- Snapshot timer `--snapshot-interval-ms` default **30 min** (0 disables the timer, log policy
  still applies); `--snapshot-logs` default **100,000**; `--max-snapshot-bytes` default **256 MiB**.
- Marks: live mark cadence ~1 s, decision-only persistence, optional checkpoint ~60 s; mark
  unhealthy/stale/deviation rejects risk-increasing orders (`503 perp_mark_*`), out-of-band limits
  reject with `400 perp_price_band`; reduce-only orders skip the mark gate.

## Evidence index

- [`perp_ledger/benches/positions.rs`](../../perp_ledger/benches/positions.rs) — 1M-position
  restore/index rebuild, canonical snapshot, bounded liquidation queries, 10k funding chunk, fill
  apply, 100k mass-crash SLO (run `cargo bench --bench positions`).
- [`perp_ledger/benches/read_budget.rs`](../../perp_ledger/benches/read_budget.rs) — per-cell read
  admission overhead.
- [`docs/PERFORMANCE.md`](../PERFORMANCE.md) and [`docs/ORDER_SYSTEM_BENCH.md`](../ORDER_SYSTEM_BENCH.md)
  — measured bench tables and caveats (single-host loopback; not a multi-host guarantee).
- [`PERPETUAL_SCALE_AUDIT.md`](./PERPETUAL_SCALE_AUDIT.md) — capacity model, WAL/mark math and
  follow-up history.
