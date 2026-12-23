# Order-system placement benchmark — 2026-12-03, updated 2026-12-22

This is the pre-tuning baseline for order entry through the ledger-enforced
order-system BFF. It measures end-to-end placement latency and throughput for
every order shape the demo ticket exposes, plus amend, cancel and the fill path.
The native three-voter ledger-vs-engine Raft comparison is in
[`RAFT_3NODE_COMPARISON.md`](./RAFT_3NODE_COMPARISON.md).

## Environment and method

- OrbStack lab on Apple Silicon. Three-voter engine shard `fx-eu-01` (EUR/USD)
  and three-voter ledger `ledger-ha` (`matchengine-ledger:arm64-v23`); BFF
  `matchengine-order-system:arm64-v26` with a 1 CPU / 512 MiB limit.
- Client path: ingress `http://orders.match-eu-1.example` (nginx → `orders`
  Service). Direct `kubectl port-forward` was only usable below ~32 concurrent
  connections; at 64 it returned connection failures, so all numbers below use
  the ingress.
- Target `eurusd` (ledger target 12), dedicated user `9001`, empty book, last
  trade `1.0`. Maker/taker prices were 0.5/1.2/1.5, so the placement suite did
  not accidentally consume liquidity. The fill test used 1.05.
- `scripts/bench_order_system.py`: Python 3 + `httpx`, HTTP/1.1 keep-alive,
  closed-loop concurrency, per-request `perf_counter` latency, 20-request
  warm-up per shape. RPS is requests divided by the run wall time.
- Each placement includes the BFF's symbol-config read, ledger `PlaceIntent`,
  engine write and ledger `BindOrder` (or `RejectOrder`). It does **not** wait
  for the ingestor to settle the event. Amend includes the ledger amend command,
  engine amend and ledger confirm/bind. Cancel includes the ledger cancel command
  and engine cancel.
- The ledger state grew during the benchmark (roughly 9.6k → 21k orders and
  25k outbox records). The per-shape suite is the cleanest snapshot; the later
  sustained runs are deliberately hot-state numbers.

Reproduce:

```sh
# one-time boundary deposits
kubectl -n match-eu-1 exec ledger-ha-2 -- ledger-cli \
  --addr ledger-ha.match-eu-1.svc.cluster.local:7100 \
  deposit --user 9001 --asset EUR --amount 1000000000
kubectl -n match-eu-1 exec ledger-ha-2 -- ledger-cli \
  --addr ledger-ha.match-eu-1.svc.cluster.local:7100 \
  deposit --user 9001 --asset USD --amount 1000000000

# establish a last trade on an empty book, then run the suite
python3 scripts/bench_order_system.py seed \
  --base-url http://orders.match-eu-1.example --target eurusd --user 9001
python3 scripts/bench_order_system.py suite \
  --base-url http://orders.match-eu-1.example --target eurusd --user 9001 \
  --count 200 --warmup 20 --concurrency 8 \
  --orders-out /tmp/eurusd-bench-orders.json

# sustained IOC concurrency sweep
python3 scripts/bench_order_system.py throughput \
  --base-url http://orders.match-eu-1.example --target eurusd --user 9001 \
  --type ioc_buy --count 1000 --warmup 50 --concurrency 1 8 16 32 64
```

## Per-shape placement (200 requests each, warm-up 20, concurrency 8)

| Shape | RPS | p50 ms | p95 ms | p99 ms |
|---|---:|---:|---:|---:|
| market buy | 339.6 | 20.42 | 41.31 | 66.20 |
| market sell | 333.5 | 18.79 | 39.49 | 51.10 |
| IOC buy | 343.4 | 17.90 | 36.70 | 56.44 |
| IOC sell | 397.4 | 17.16 | 26.98 | 35.46 |
| FOK buy | 377.7 | 18.09 | 36.32 | 56.42 |
| FOK sell | 446.4 | 16.68 | 25.08 | 29.21 |
| limit buy (GTC) | 406.5 | 16.94 | 27.42 | 32.09 |
| limit sell (GTC) | 337.2 | 20.30 | 53.51 | 65.03 |
| post-only buy | 422.6 | 18.09 | 25.54 | 29.97 |
| iceberg sell | 286.1 | 23.80 | 48.61 | 59.31 |
| GTD buy | 277.5 | 23.40 | 52.16 | 63.94 |
| Day buy | 282.1 | 23.71 | 44.99 | 60.40 |
| stop-market buy (parked) | 272.5 | 23.94 | 46.70 | 59.86 |
| stop-limit buy (parked) | 302.5 | 21.86 | 37.36 | 59.61 |
| amend (same price, volume 1→2) | 112.8 | 58.67 | 132.78 | 153.00 |
| cancel | 209.6 | 30.58 | 74.94 | 90.54 |

Parked stop placements returned `200` with an empty event list; the orders were
bound and later cancelled successfully. The benchmark's stop place responses
carry no event, so cleanup tracks their sequences rather than an event kind.

## Sustained IOC placement (1,000 requests per concurrency)

| Concurrency | RPS | p50 ms | p95 ms | p99 ms |
|---:|---:|---:|---:|---:|
| 1 | 74.9 | 12.44 | 19.10 | 27.83 |
| 8 | 335.3 | 21.18 | 39.52 | 50.10 |
| 16 | 306.7 | 42.90 | 100.39 | 153.10 |
| 32 | 134.6 | 178.84 | 587.04 | 866.09 |
| 64 | 99.2 | 387.06 | 1847.64 | 3007.47 |

The system peaks around **335-420 orders/s at concurrency 8**. Beyond that,
latency grows superlinearly and throughput falls. CPU is not the limit; see the
component snapshot below.

## Component snapshot (2,000 IOC placements)

| Run | RPS | p50 / p99 ms | BFF CPU s | ledger CPU s | engine CPU s | ledger entries | engine entries |
|---|---:|---:|---:|---:|---:|---:|---:|
| C=8 | 417.7 | 17.4 / 42.4 | 0.468 | 1.235 | 0.739 | 4,895 | 2,742 |
| C=32 | 157.0 | 148.9 / 783.5 | 0.664 | 2.127 | 1.184 | 4,923 | 2,612 |

The CPU figures are cgroup deltas over the run (core-seconds). At C=8 the BFF
used ~0.09 core, the ledger leader ~0.24 core and the engine leader ~0.14 core;
the 1 CPU BFF limit was never the constraint. The ledger leader also had
`nr_throttled = 0` in its cgroup.

**Write amplification.** Each IOC order costs two synchronous ledger Raft
entries (`PlaceIntent` and `BindOrder`) and one engine Raft entry. Measured:
~2.45 ledger entries and ~1.37 engine entries per order with the dispatcher
running; ~2.1 and ~1.0 with the dispatcher off. The difference is duplicate
work from the standalone outbox dispatcher racing the BFF's inline dispatch:

| C=32, 1,000 IOC | RPS | p50 ms | p99 ms | ledger entries/order | engine entries/order |
|---|---:|---:|---:|---:|---:|
| dispatcher on | 208.4 | 114.9 | 588.7 | 2.46* | 1.31* |
| dispatcher off | 228.1 | 103.9 | 521.4 | 2.13 | 1.02 |

`*` entries/order for the dispatcher-on case are from the 2,000-request C=32
run above; the 1,000-request run's RPS and latency are the direct comparison.
The direct RPS difference is about 10%; the longer 2,000-request baseline and
1,000-request off run differ more (157 vs 228) but also differ in run length and
ledger-state backlog.

The duplicate engine `Place` is deduplicated by the engine's `intent:<id>` key,
but it still costs a Raft entry before the state machine deduplicates it. This
is the clearest single tuning target.

The ingestor-off experiment (dispatcher also off) measured 164.7 RPS at C=32,
p50 138.0 ms, with 2.04 ledger entries/order. It did not improve the saturated
path and ran with a large event backlog, so it is inconclusive as an isolation
test; the ingestor's `ApplyEngineEvents` pages are not the dominant cost at this
load.

## Fill path (100 makers + 100 takers, concurrency 8)

| Run | RPS | p50 ms | p95 ms | p99 ms | events |
|---|---:|---:|---:|---:|---|
| maker sell 1.05 | 251.7 | 22.91 | 64.20 | 66.01 | 100 rested |
| market buy 1 each | 294.9 | 19.38 | 53.91 | 95.35 | 100 fill |

All 100 market buys filled against the maker book at 1.05. The ledger cursor
caught the engine event tail within ~1 s, the book emptied, and user 9001
returned to 1,000,000,000 USD / 1,000,000,000 EUR with 0 held. Settlement is
asynchronous and is not included in the placement latency above.

## Findings

1. **The ledger is the cost center, not the BFF CPU.** A ledger-enforced place
   is two ledger Raft writes plus one engine Raft write. At C=8 the ledger leader
   used ~0.24 core and the engine leader ~0.14 core while delivering ~418
   orders/s; the BFF used ~0.09 core. The BFF's 1 CPU limit is not the current
   bottleneck.
2. **The standalone dispatcher duplicates inline work.** It claims a newly
   created Submit outbox record before the BFF's inline engine write and bind can
   finish. The engine deduplicates the second Place, but both the engine entry
   and the dispatcher's BindOrder are still paid for. In the direct 1,000-request
   C=32 comparison, turning the dispatcher off raised throughput from 208 to 228
   RPS (~10%); the longer runs show engine entries per order falling from ~1.31
   to ~1.02. A short claim grace period, or an inline-path claim before the
   engine call, would recover this.
3. **Throughput peaks at ~335-420 RPS (C=8) and collapses at C=32-64** while
   component CPU stays low. The next step is instrumentation of the ledger and
   engine Raft client queues/fsync wait (OpenRaft runtime stats, tokio-console),
   plus batch placement, rather than adding CPU.
4. **Amend is the slowest shape** (p50 58.7 ms, ~113 RPS at C=8): it adds the
   ledger amend command, engine amend and ledger confirm/bind on top of the
   placement path. Cancel is cheaper (p50 30.6 ms, ~210 RPS).
5. **Market orders are not slower than limits** despite the extra depth and
   last-trade read (p50 ~19-20 ms vs ~17-20 ms for limit/IOC). The ledger and
   engine round trips dominate the reference-price read.
6. **A terminal-event/bind race was observed.** When a market/IOC order has no
   fill, the engine's `cancelled` event can reach the ingestor before the BFF's
   `BindOrder`. The ledger deliberately ignores terminal events for unbound
   sequences, so the order stays open and its hold is stuck. The benchmark left
   2 of 200 market sells (1%) and 15 of roughly 10k IOC orders (~0.15%) in this
   state. The holds were repaired through the supported console
   `cancel-intent` action; user 9001 was restored to 0 held. This is a
   correctness issue to fix before further load tuning. The final fix is
   `BindAndFinish`: record the engine sequence and mark the intent terminal in
   one ledger entry, so the ingestor can ignore or re-apply the event safely and
   the sequence remains available for audit.

## Tuning implemented (2026-12-03)

1. **Terminal/bind race fixed.** The BFF now inspects the place response. A
   `cancelled`/`expired` event for the placed sequence with no fill submits
   `BindAndFinish`, which records the engine sequence and marks the intent
   terminal in one Raft entry. The ingestor can therefore ignore the event as
   unbound or find the order already terminal; either way the sequence is kept
   for audit and the hold is released. A terminal event with a fill still binds;
   the fill stalls the ingestor until the bind and then settles normally. The
   same rule is applied per item in the batch endpoint.
2. **Dispatcher grace and outbox-state guard.** The dispatcher records the first
   time it sees a Submit/Cancel/Amend record and defers it for 2 s
   (`--grace-ms`). It also re-reads the order view before dispatching and skips
   any record whose outbox state is already Done, so an inline bind/confirm wins
   even if the claim arrived first.
3. **Batched binds and batch entry.** The ledger has a `BindOrders` command that
   applies many `(order_id, sequence)` binds in one Raft entry, with a
   pre-validation pass so a conflict cannot partially bind a batch. The BFF has
   `POST /demo/api/orders/batch` (up to 64 orders, one target): it reserves all
   intents with one ledger `SubmitBatch` RPC/entry, submits one engine `Batch`
   entry, and binds the resting results with one `BindOrders` entry. Single-order
   placement still uses the two synchronous ledger writes; a full single-order
   place+bind collapse would need an engine-side sequence preallocation. The
   ledger-side batch ceiling is measured in
   [`RAFT_3NODE_COMPARISON.md`](./RAFT_3NODE_COMPARISON.md) (155k intents/s at
   C=32/batch=128 with every-append fsync).
4. **Bounded ledger growth.** Completed outbox records are capped at 4,096 (the
   console keeps recent history; Pending/Dead records are never pruned), and the
   ingestor's default engine event page is 1,000 instead of 500. Terminal-order
   retention still needs a snapshot migration and is listed as open below.
5. **Fsync knob, default durable.** The ledger binary accepts
   `--wal-sync <true|false>`; the default remains true. Setting it false is an
   explicit durability trade-off for a lab run and is not enabled by the lab CR.
6. **BFF worker knob.** `--workers` / `ORDER_SYSTEM_WORKERS` pins the actix
   worker count. The default stays 0 (actix host-CPU default), since the BFF used
   well under one core in the baseline; on a 1 CPU limit, setting 1-2 is the
   first thing to try if a tuned ledger makes the BFF the limit.
7. **Stored-intent retry guard.** `PlaceIntent` now returns the existing intent
   state. If a client retries with the same `client_order_id` and the intent is
   no longer `PendingSubmit`, the BFF returns the stored ledger order
   (sequence/state) without writing to the engine. This closes the dedupe-window
   hazard for open and terminal intents; a `PendingSubmit` retry still goes
   through the idempotent engine key because the original outcome may be unknown.

## Post-tuning re-run (ledger arm64-v24/v25, BFF arm64-v28/v29)

The tuning above was rolled out ledger-first (three voters, then workers) and
then the BFF. The re-run used the same ingress, target and user. The ledger had
already grown to 22k-28k retained orders; the single-order C=8 number is a
hotter-state comparison, not a clean before/after of the same state. The
numbers below were measured on BFF v27; v28 adds the duplicate
`client_order_id` rejection inside a batch and v29 adds `BindAndFinish` plus
the stored-intent retry guard, neither of which changes the resting/batch
throughput path.

**Single-order IOC, 2,000 requests:**

| Run | RPS | p50 ms | p99 ms | ledger entries/order | engine entries/order |
|---|---:|---:|---:|---:|---:|
| C=8 post-tuning | 351.4 | 20.3 | 54.0 | 2.11 | 1.03 |
| C=8 pre-tuning | 417.7 | 17.4 | 42.4 | 2.45 | 1.37 |
| C=32 post-tuning | 213.4 | 108.2 | 556.2 | 2.15 | 1.03 |
| C=32 pre-tuning | 157.0 | 148.9 | 783.5 | 2.46 | 1.31 |

- The dispatcher duplicate is gone: engine entries/order are now ~1.03 at both
  concurrency levels (was 1.31-1.37). Ledger entries/order fell from ~2.45 to
  ~2.13 on average.
- C=32 improves **+36% RPS** and **-29% p99** even on a larger ledger state.
- C=8 is lower than the earlier baseline. The ledger state grew from ~15k to
  ~28k retained orders between the two runs. `ApplyEngineEvents` now journals only the
  touched entries instead of cloning the state per page, so this size sensitivity should
  shrink; the batch path below remains the throughput path.

**Batch entry (`POST /demo/api/orders/batch`, 64 resting limits per batch):**

| Run | Batches | Orders | Batch p50 | Per-order ms | Orders/s | Bind errors |
|---|---:|---:|---:|---:|---:|---:|
| concurrency 4 | 10 | 640 | 50.5 ms | 0.790 | 2,745 | 0 |
| concurrency 8 | 8 | 512 | 70.4 ms | 1.099 | 4,326 | 0 |

All batch items produced `rested` events and the batched `BindOrders` succeeded.
The cleanup (individual cancels, outside the measured window) ran at 251-403
cancels/s. Batch entry is **~12x the post-tuning single-order C=8 rate** and
~20x lower per-order latency (0.79-1.10 ms vs 20.3 ms p50). These runs predate
the `SubmitBatch` reservation (they issued concurrent `Submit` calls); the
ledger-side batch ceiling is in
[`RAFT_3NODE_COMPARISON.md`](./RAFT_3NODE_COMPARISON.md). End-to-end
intent → engine → ledger latency for the `AwaitPending` watch and ingestor
retry/stream options is in
[`LEDGER_PIPELINE_LATENCY.md`](./spot/LEDGER_PIPELINE_LATENCY.md).

**Terminal race check (v24/v28):** one no-fill market buy produced a cancelled
event; the ledger order was `cancelled` with `engineSequence: null`, price
1.05105 and hold 0. That missing sequence was the audit gap that motivated
`BindAndFinish`. After 4,000 single IOC orders plus 1,152 batch orders there
were no stuck holds for user 9001 (1B USD/EUR, 0 held).

**Terminal audit + retry hardening (v25/v29):**

- A no-fill market buy now records the sequence: the ledger order is
  `cancelled` with `engineSequence: 56347`, price 1.05105 and hold 0, and it is
  found by both `?sequence=56347` and `?order_id=...`.
- Retrying the same `client_order_id` returns the stored result
  (`sequence=56347`, `state=cancelled`, empty events) and leaves the engine log
  index unchanged (`53,936 -> 53,936`): no second engine write.
- Retrying an open limit order returns the stored `open` sequence with the
  engine log unchanged; a subsequent cancel releases the hold.
- A two-item batch of no-fill market buys returns `state=cancelled` with
  sequences 56350/56351, and both ledger orders have their `engineSequence`
  recorded and hold 0.
- After all checks, user 9001 is back to 1B USD/EUR with 0 held.

## Ledger-only dispatcher path (2026-12-04)

> Measured with the then-default `ORDER_WAIT_MS=1000`, i.e. the BFF waited for
> the dispatcher bind. The default is now `0` (return after the intent); the
> intent-only numbers are in the next section. The two sections share the same
> environment and target.

The default entry mode for a target with `ledgerAddr` is now **ledger-only**: the
BFF writes `PlaceIntent`/`CancelIntent`/`AmendIntent` and waits for the
standalone dispatcher to perform the engine write and bind. The BFF no longer
writes the engine (`--order-entry inline` is the migration fallback), so the
inline numbers above no longer describe the deployed path.

Environment: same OrbStack lab and target `eurusd` (ledger target 12), engine
`matchengine-raft:k8s-nats-arm64-v12`, ledger `matchengine-ledger:arm64-v33`,
BFF `matchengine-order-system:arm64-v34`, dispatcher `poll=25ms`, BFF
`ORDER_WAIT_MS=1000`, empty book, last trade 1.0, user 9001 with 1B EUR/USD.
Direct `kubectl port-forward` worked at every concurrency below; the host was
busy (load average 19-48 on 10 cores), so absolute values are pessimistic.

### Sustained IOC placement (100 requests per step, warm-up 10)

| Concurrency | RPS | p50 ms | p95 ms | p99 ms |
|---:|---:|---:|---:|---:|
| 1 | 12.1 | 78.2 | 122.0 | 149.9 |
| 2 | 24.2 | 76.9 | 123.1 | 147.0 |
| 4 | 45.3 | 77.8 | 155.4 | 255.5 |
| 8 | 86.7 | 85.9 | 131.4 | 146.5 |
| 16 | 78.5 | 197.7 | 262.8 | 276.6 |
| 32 | 59.2 | 399.0 | 473.6 | 475.8 |
| 64 | 62.5 | 463.3 | 745.2 | 774.8 |

The fixed cost is **~78 ms per placement**: at C=1 the client pays 12.1
orders/s, and latency stays flat through C=4 because requests pipeline. Throughput
peaks at **~87 orders/s around C=8**; above that the queue grows (p50 198 ms at
C=16) and the rate falls toward ~60/s on this loaded host.

### Per-shape suite (100 requests per shape, warm-up 10, concurrency 16)

| Shape | p50 ms | p99 ms |
|---|---:|---:|
| market / IOC / FOK / GTC / post-only / iceberg / GTD / Day / stops | 206-325 | 317-605 |
| cancel | 238.6 | 482.9 |
| amend (volume 1→2) | 1081.0 | 1203.1 |

Amend p50 is the BFF's full 1 s wait: 110 concurrent amends exceed the
dispatcher's serial capacity, so the response is the still-pending ledger view.
At low concurrency the same amend completes in **211 ms p50** (n=10, sequential),
place in **85 ms p50** and cancel in **139 ms p50**. The engine's own HTTP
`/write` on the leader is **0.20 ms p50** (n=20), so the engine is not the cost.

### Where the 78 ms goes

1. BFF `PlaceIntent` — one ledger Raft write (~holds + intent).
2. Dispatcher idle poll — up to 25 ms (`--poll-ms`).
3. Dispatcher claim — one replicated `ClaimOutbox` write per page (amortized),
   then one engine `/write` (0.2 ms) and one `BindOrder` ledger Raft write per
   order, **sequentially**: `run_once` dispatches its claimed page with
   `for record in records { dispatch_one(record).await }`.
4. BFF wait — polls the ledger intent every 10 ms until the bind is visible.

Two ledger Raft writes plus the dispatcher's serial engine-write/bind loop are
the ceiling. The 2026-12-03 inline baseline reached 335-420 orders/s at C=8; the
ownership change costs roughly **4x throughput** at C=8 because the BFF can no
longer overlap its engine write with the ledger writes. The batch endpoint does
not recover it: it reserves N intents concurrently but then waits for the same
per-item dispatcher submissions.

### Ledger-mode behaviour and the terminal/bind race

- A ledger-enforced response has an **empty `events` list** and `log_index: 0`;
  `sequence` is the ledger's `engineSequence`. The script no longer warns about
  missing event kinds in this mode and amend takes the new sequence from
  `body["sequence"]`.
- The dispatcher's submit path binds on success and rejects on an application
  rejection, but it does **not** call `BindAndFinish` for a terminal-without-fill
  placement (a market/IOC order cancelled inside the same engine entry). The
  ingestor ignores lifecycle events for unbound sequences, so the race that the
  inline BFF fixed is still open here: this run left 14 IOC orders `open` with
  their holds retained, and 10 more from earlier runs were in the same state.
  All were repaired through the console `cancel-intent` action; user 9001 is back
  to 1B EUR/USD with 0 held and the book is empty.
- Cleanup with the old sequence fails (`404 order_not_found`) once an amend has
  re-inserted the order under a new sequence, which is why the response sequence
  has to be tracked.

### Follow-ups

- Dispatch a claimed page concurrently (bounded) and/or send one engine `Batch`
  plus one `BindOrders` per page; this is the main throughput lever now.
- Use `BindAndFinish` in the dispatcher's submit path for terminal-without-fill
  results (done in ledger `arm64-v34`). The recovery path that binds an intent
  already found in the engine still binds without a terminal check; it needs the
  same decision when the engine can report the order's terminal state.
- Batch `PlaceIntent` so a batch costs one ledger write for the reservation.
- Re-run on a quiet host and on the ingress before publishing a production
  sizing number.

## Intent-only placement (2026-12-04)

Placement is the durable reservation: the BFF writes `PlaceIntent` (or
`CancelIntent`/`AmendIntent`) and returns `202` with `intent_id` and
`status_url`. The dispatcher's engine write and the ingestor's settlement are
**execution**, measured separately. `ORDER_WAIT_MS=0` is now the default; a
positive value restores the synchronous bind above.

Same lab and client path, but through the ingress (`http://orders.match-eu-1.example`)
because it was the lower-latency proxy. Every response was `202`.

### Placement-only IOC (200 requests per step, warm-up 20)

| Concurrency | RPS | p50 ms | p95 ms | p99 ms |
|---:|---:|---:|---:|---:|
| 1 | 33.4 | 19.9 | 76.2 | 164.5 |
| 8 | 241.1 | 27.6 | 53.1 | 58.5 |
| 32 | 129.2 | 177.0 | 574.8 | 670.5 |
| 64 | 113.8 | 377.3 | 1310.5 | 1563.2 |

- C=8 placement is **241 orders/s at 27.6 ms p50**, versus 86.7 orders/s at
  85.9 ms for the wait-for-bind path: 2.8x the rate and 3x lower latency.
- C=1 is 33/s (~30 ms per request): the request still reads the symbol config
  and reference price from the engine, sizes the hold, and commits one ledger
  entry, but it no longer waits up to 1 s for the dispatcher.
- The C=32/64 collapse (129/s then 114/s, p99 above 0.5 s) is the same shape the
  inline baseline showed; the ceiling is now the ledger placement path, not the
  single dispatcher.

### CPU is not the bottleneck

2,000 IOC placements at C=8 (472 orders/s, every response `202`) with cgroup
`cpu.stat` deltas over the 4.23 s run:

| Component | CPU s | Cores | % of one core | Throttled |
|---|---:|---:|---:|---:|
| Order BFF | 0.40 | 0.10 | 9.5% | 0 |
| Ledger leader | 1.30 | 0.31 | 30.6% | 0 |
| Ledger follower A | 0.86 | 0.20 | 20.2% | 0 |
| Ledger follower B | 0.87 | 0.20 | 20.5% | 0 |
| Dispatcher | 0.21 | 0.05 | 5.0% | 0 |
| Engine leader | 0.41 | 0.10 | 9.7% | 0 |

The whole cell used about one core for 472 orders/s; the ledger has a 2-core
limit, the BFF 1 core, and `nr_throttled` stayed zero everywhere. The ceiling is
the per-entry write path — one `PlaceIntent` plus one `BindOrder` per order —
not CPU. A fresh single-node ledger measured **4.9 ms per write with
`--wal-sync true` and 0.8 ms with fsync off** (200 deposits per run); the fsync
mode below changes latency much more than the C=8 throughput plateau.

### WAL fsync mode (2026-12-04)

The ledger fsyncs every append by default. `LedgerService.spec.walFsyncMs: 2`
(`--wal-fsync-ms 2`) keeps the writes and fsyncs the active segment on a
background task, so a placement no longer waits for its own flush. Same
in-process sweep, one ledger roll apart (200 requests per step):

| Concurrency | every append | 2 ms | 10 ms |
|---:|---:|---:|---:|
| 1 | 33.4 / 19.9 ms | **321.5 / 2.0 ms** | 271.1 / 2.6 ms |
| 8 | 241.1 / 27.6 ms | **465.1 / 14.6 ms** | 368.0 / 15.8 ms |
| 32 | 129.2 / 177 ms | **231.3 / 89 ms** | 153.5 / 145 ms |
| 64 | 113.8 / 377 ms | **222.6 / 217 ms** | 108.7 / 400 ms |

The single-client latency is the real win: p50 drops from 19.9 ms to 2.0 ms
because the client no longer pays the 4.9 ms fsync. At C=8 the steady-state
throughput is close to the durable baseline in the longer 2,000-request run
(472 -> ~435 orders/s): group commit had already amortised the fsync across
concurrent writers, so removing the wait mainly helps latency, not the C=8
plateau. The 2 ms setting also beats 10 ms on this host (2 ms is below the
~4.9 ms fsync cost, so the worker runs continuously; 10 ms measured noisier and
slower at C=32/64). The lab used `walFsyncMs: 2` for this comparison and then
went back to the durable every-append default (removing the field restores it)
once the submit coalescer made one entry cover many placements. Production
cells should keep every-append fsync until a durability budget is agreed.

The C=32/64 collapse is unchanged by fsync mode, which points at the one-entry
per order write path rather than the disk. That is what
[`docs/QUEUE_OF_QUEUES.md`](./QUEUE_OF_QUEUES.md) addresses.

### Execution after the 202

For 20 sequential IOC placements, the ledger order reached a terminal state
(`cancelled`) in **451 ms p50 / 665 ms p95** after the placement response. That
is the dispatcher poll plus engine write plus bind — execution, not placement.

The same run also showed the terminal/bind race in the pre-v34 dispatcher:
**7 of 20** IOC orders stayed `open` with their holds retained because the
ingestor applied the engine's `cancelled` event before the dispatcher bound the
sequence. The dispatcher now sends `BindAndFinish` for a no-fill terminal event
(ledger `arm64-v34`); the post-fix check resolved **20 of 20** IOC orders as
`cancelled` (execution p50 344 ms, p95 440 ms) with no stuck holds.

## In-cluster placement after submit coalescing (2026-12-04)

The ingress curves above measured the proxy as much as the BFF: the single
ingress-nginx controller had a 100m CPU request and served a trivial
`GET /api/v3/time` at 813 rps (C=1) but only 275 rps at C=32 while its request
latency grew to 72 ms. The controller now requests one CPU
(`k8s_control_plane/deploy/ingress-nginx.yaml`), but the honest placement
measurement uses an in-cluster generator and bypasses the proxy hop.

Method: `fortio load` in a `fortio/fortio` pod in `match-eu-1`, 10 s per step,
keep-alive, `POST http://<orders ClusterIP>:24300/demo/api/orders` with
`X-Demo-Action: submit`, IOC buy at 1.2 for user 9001 / target `eurusd`.
Ledger `matchengine-ledger:arm64-v38`, wire 6, every-append fsync (durable
default), three voters, one BFF replica (1 CPU limit). The sweep ran while the
dispatcher was draining the previous 128-way burst, so the ledger leader was
also serving binds; treat the rates as conservative.

| Concurrency | Orders/s | p50 ms | p99 ms |
|---:|---:|---:|---:|
| 1 | 220 | 3.0 | 25.0 |
| 8 | 844 | 6.7 | 43.9 |
| 32 | 2,795 | 7.7 | 58.6 |
| 64 | 4,244 | 8.6 | 74.9 |
| 128 | 6,752 | 13.5 | 74.1 |
| 128, 20 s (HPA scaled to 2 replicas) | **8,907** | — | — |

Every response was `202` with `state: pending_submit`. This is the placement
contract: the ledger commits the durable reservation and the dispatcher owns
execution. The earlier every-append baseline through the ingress was 33 / 241 /
129 / 114 orders/s at C=1/8/32/64, so the curve is now bounded by the BFF and
the ledger write path rather than the proxy.

What each placement still costs: one engine gRPC `Read("symbol_config")` to a
follower (the BFF caches nothing), one ledger `PlaceIntent` submit (coalesced
with other in-flight submits by the ledger API into one Raft entry, and several
entries per WAL append/fsync since the 2026-12-05 group-commit change), and the
HTTP response. The BFF pods stay around 100m CPU at C=64 and the HPA doubles
the aggregate rate, so the next placement win is either caching the immutable
symbol config in the BFF or adding replicas.

The 128-concurrency burst created ~180k intents faster than the dispatcher
could execute them, which exposed and fixed the quarantine policy described in
[`QUEUE_OF_QUEUES.md`](./QUEUE_OF_QUEUES.md#quarantine-must-not-punish-a-burst).

Dispatcher execution was then the bottleneck: with the per-record path
(`--batch-max 1`) a 434-intent backlog drained at **~142 orders/s**, because each
outbox record costs one engine write and one ledger bind, both waiting on the
engine shard's every-append WAL fsync (`walFsync: every` in the lab). The batched
path (`--batch-max 128`, ledger `matchengine-ledger:arm64-v40`, wire 6, three
voters) groups a claimed page into one engine `MatchEngineRequest::Batch` and one
`LedgerCommand::Batch`:

| Backlog | Path | Drain | Rate |
| ---: | --- | ---: | ---: |
| 434 | per-record (`batch_max=1`) | 3.05 s | ~142 orders/s |
| 2,001 | batched (`batch_max=128`) | ~0.6 s | ~3,300-3,700 orders/s |

The batched drain stepped 2,001 → 1,233 → 593 → 0 in 0.2 s samples, so the
rate is bounded by the claim/engine/bind round-trips per 128-record page, not
by per-order fsyncs. Under sustained placement (41,271 IOC orders in 10 s at
C=64, 4,108 orders/s, all `202`) the dispatcher built a 19,959-intent backlog and
cleared it in ~6 s (~3,300/s), with `ledger_holds` back to 0 and no quarantine.
Execution is no longer the placement bottleneck; the remaining placement cost is
the BFF's per-order `symbol_config` read and the ledger submit RPC.

## Still open

- **Single-order place + bind collapse (explicitly deferred, #67c).** The engine
  assigns the order sequence during apply, so one ledger command cannot both
  reserve and record it without an engine-side sequence preallocation or an
  optimistic sequence/protocol change. The batch endpoint is the current
  amortized path: one engine entry and one ledger bind per batch. Do not add a
  speculative BFF-side sequence guess.
- **Dispatcher batching follow-ups.** `--batch-max` page batching is implemented
  (one engine `Batch` and one `LedgerCommand::Batch` per claimed page, measured
  above). A `FinishOrders` batch variant and batch cancel remain
  ([`QUEUE_OF_QUEUES.md`](./QUEUE_OF_QUEUES.md)).
- **Terminal-order retention.** The v7 snapshot migration caps terminal orders at 100,000 and
  prunes their client/sequence/outbox bindings; #41e adds the bulk `prune-quarantined` console
  action for unbound Submit quarantines (releases their holds, then the terminal cap prunes them).
  Bound quarantines still need per-order rebind/cancel. `ApplyEngineEvents` now uses the touched-
  entry undo journal for page atomicity; the outbox cap and terminal/quarantine pruning keep the
  journal and snapshot footprint bounded.
- **Batch cancel.** Cleanup still uses one cancel per order; a batched cancel
  would complete the symmetric batch lifecycle.
- **Fsync mode.** `--wal-sync=false` is available but remains an explicit
  durability decision; the lab keeps durable writes.
- **Cross-pod rate-limit CAS.** Same-pod concurrent same-key charges are now
  coalesced into one shared-KV read/CAS update (#67c), but cross-pod conflicts
  still retry and the shared KV hop remains on Binance-compatible routes because
  removing or locally caching it would weaken the shared per-user quota. Keep
  the hop; coalescing preserves per-request headers and exhaustion order.
- **BFF worker/CPU tuning.** Symbol configuration, perp instrument, delivery
  contract, and option contract/target-status reads are cached/coalesced on the
  order path (#67c); worker pinning remains optional if a tuned ledger makes the
  BFF the limit.

## Caveats

- Lab numbers on OrbStack, not production hardware or networking.
- Ingress adds a proxy hop. Direct port-forward was not a valid high-concurrency
  path (connection failures at C=64).
- The ledger state grew during the run. The per-shape table was captured at
  ~9.6k retained orders; the sustained C=32 runs are hotter and should be read
  as a degraded-state comparison.
- The book was empty for the placement suite, so matching and depth-walk costs
  are not represented there; the 100×100 fill test is the separate fill-path
  measurement.
- The Python/httpx client is a closed-loop benchmark, not a production load
  generator. Its own overhead is small relative to the 12-24 ms p50 at C=1-8 but
  is present.

## 1M-account ledger gRPC soak (#41d, 2026-12-09)

This is a fresh-cell, in-process ledger measurement, separate from the
OrbStack order-system HTTP runs above. It exercises the gRPC `GetAccount` and
`Submit(Deposit)` paths after restoring a **1,000,000-user / 2,000,001-account-row
/ 1,000,000-hold** snapshot. The fixture is written with the `accounts`
benchmark helper, so the measured state is preloaded and the read path does not
perform a full-state clone.

- Apple-silicon development host, Rust 1.93.1, release bench profile.
- One-voter OpenRaft ledger on loopback with no WAL fsync (`None`); API server
  and client are in the same process.
- Fixture snapshot: **57,900,982 bytes (55.2 MiB)**.
- Startup below includes snapshot open/validate, Raft initialization and API
  server bind; it excludes fixture construction.
- Reads: 1,000,000 sequential `GetAccount` calls, split across 1 or 8
  `LedgerClient`s. Writes: 100,000 sequential `Deposit` submissions (one Raft
  entry each, no explicit client-side batching).
- p50/p99 are per-request wall-clock round trips through tonic.

Reproduce:

```sh
LEDGER_BENCH_GRPC_USERS=1000000 \
LEDGER_BENCH_GRPC_READS=1000000 \
LEDGER_BENCH_GRPC_CLIENTS=1 \
LEDGER_BENCH_GRPC_WRITES=100000 \
  cargo bench --manifest-path ledger/Cargo.toml --features bench-support \
  --bench grpc_accounts
```

Set `LEDGER_BENCH_GRPC_CLIENTS=8` for the eight-client row.

| Phase | n | Clients | p50 | p99 | Max | RPS |
|---|---:|---:|---:|---:|---:|---:|
| `GetAccount` | 1,000,000 | 1 | 42.25 µs | 139.58 µs | 44.73 ms | 19,086 |
| `GetAccount` | 1,000,000 | 8 | 255.75 µs | 456.83 µs | 67.70 ms | 30,262 |
| `Submit(Deposit)` | 100,000 | 1 | 104.00 µs | 318.00 µs | 19.42 ms | 8,113 |
| `Submit(Deposit)` | 100,000 | 1 | 98.42 µs | 394.17 µs | 16.86 ms | 8,198 |

The two write rows are two runs of the same shape. Startup measured
0.57-0.95 s and fixture setup 1.00-1.11 s across the same runs.

**Interpretation.** A point `GetAccount` stays in the tens of microseconds at
1M accounts; eight concurrent clients raise per-request p50 because the loopback
RPC and state lock are shared, but aggregate throughput rises from ~19k to
~30k reads/s and p99 stays below 0.5 ms. Sequential gRPC deposits sustain
~8.1k writes/s with p99 below 0.4 ms. These are loopback figures with no WAL
fsync; they isolate API/state cost, not Kubernetes networking or durable-write
latency. The read result is the relevant #41d check: the 1M-account state does
not reintroduce a full-state clone on the point-read path.

The later #41c zero-copy envelope, pooled-buffer and dedicated-runtime follow-up on the same
benchmark is recorded in
[`PERFORMANCE.md`](./PERFORMANCE.md#ledger-zero-copy-codec-buffer-pool-and-dedicated-runtime-41c-2026-12-22).


## Order-entry critical-path audit and hop removal (#67c, 2026-12-22)

This pass used the #67a per-hop histograms (`bff_total`, `bff_engine_write`,
`bff_ledger`, `bff_outbox_wait`) plus source audit. It removed the per-placement
replicated `symbol_config` engine `Read`, added bounded mark/config caches, and
coalesced shared rate-limit CAS batches, while preserving ledger/engine
authoritative rejection, holds, idempotency and fail-closed behavior.

### Measured BFF effect (single-node local loopback, reference Apple M4)

Same local recipe as the #67a BFF study (Rust 1.100.1, release, single-node
engine `RAFT_WAL_FSYNC_MS=60000`, 64 clients, 5,000 offered requests/s, 12 s,
200-request microburst at +6 s). These are separate single runs on a host with
varying background load; treat P50 as the signal and tails as noisy.

| Hop / client metric | Before #67c | After #67c |
|---|---:|---:|
| `bff_total` P50 / P99 | 3.41 ms / 10.49 ms | **1.84 ms / 4.72 ms** |
| `bff_engine_write` P50 / P99 | 1.57 ms / 5.24 ms | 1.44 ms / 4.19 ms (unchanged path) |
| BFF residual (`bff_total` − `bff_engine_write`, P50) | ~1.84 ms | **~0.39 ms** |
| Client service P50 / P99 | 3.67 ms / 11.29 ms | **2.13 ms / 5.16 ms** |
| Client open-loop + burst P50 / P99 | 5.14 ms / 13.93 ms | **4.19 ms / 8.35 ms** |

The inline spot path's per-placement `symbol_config` RPC is now served from the
1 s per-target cache (P50 residual fell by ~1.45 ms; engine `grpc_total` stayed
~0.52-0.59 ms). In the ledger-only stack (32 clients, 500 offered/s, 8 s),
`bff_total` P50 stayed ~14.68 ms and `bff_outbox_wait` P50 stayed ~12.6-13.6 ms:
the dispatcher poll wait dominates and its run-to-run jitter exceeds the saved
symbol read, so the inline stack is the clean measurement of that removal. A
later ledger run had a ~700 ms host contention stall in seconds 2-3; do not use
its tails as a regression signal.

### Changes and preserved semantics

- **Symbol configuration cache** (`order_system/src/state.rs`):
  `EngineBackend::symbol_config_cached` holds `symbol_cache` during a fetch so a
  cold burst coalesces into one engine `Read`, serves it for
  `SYMBOL_CONFIG_CACHE_TTL = 1 s`, never caches errors, and `ConfigureSymbol`
  clears it after the write attempt. The engine still validates symbol/terms on
  apply; tests cover TTL expiry after node shutdown and invalidation on
  `ConfigureSymbol` (`state::tests::symbol_config_cache_reads_once_until_ttl_or_configure`).
  Fee/tick terms stale for at most 1 s are bounded by the engine/ledger
  authoritative checks; config is immutable once trading starts.
- **Perp and delivery mark caches** (`perp_flow.rs`, `delivery_flow.rs`):
  successful mark HTTP reads are cached for `MARK_CACHE_TTL = 50 ms` under a
  per-client lock (concurrent guards coalesce, sequential guards reuse the same
  observation). HTTP errors and 404s are never cached. Every guard still
  re-evaluates health, timestamp freshness against the caller's `now_ms`,
  positive mark, price band, delivery live provenance and deviation against the
  previously accepted mark. The ledger repeats its own gate on reservation. A
  newly unhealthy mark can be observed up to 50 ms late (bounded); acceptable
  for the mark publication cadence and documented here rather than claiming
  zero-staleness. Tests: perp guard hit count (two guards = one request, after
  TTL = second request) and delivery `healthy_mark_read_is_cached_until_ttl`
  plus deviation test refreshed after TTL.
- **Perp instrument / delivery contract cache** (found in the same audit):
  perp `instrument()` is immutable after `ConfigureInstrument` and is cached
  for 1 s; delivery `contract()` caches only a Trading contract for 250 ms and
  refreshes immediately for non-Trading states, so reopen is not hidden. Both
  remain authoritative in the ledger (hold/leverage/status/shape checks).
- **Options contract and target-status RPCs** (`options_flow.rs`):
  `contract_fresh()` and `target_close_only()` now coalesce concurrent callers
  by arrival time without serving a completed read to a later sequential
  caller (fresh reads stay fresh for the contract/phase endpoints and quote
  margin path). Order entry uses a 250 ms `contract_for_entry` cache only while
  the status accepts new risk (or reduction for reduce-only) and a 250 ms
  `target_close_only_for_entry` cache only for an open gate; a cached
  non-Trading contract or closed target is re-probed immediately. The ledger
  `PlaceOptionIntent` gate remains authoritative and recomputes the hold/terms.
  This removes two synchronous ledger RPCs per steady option placement
  (contract + target status) while retaining burst coalescing when cold;
  existing close-only quote/place/reject and reduce-only tests pass.
- **Shared NATS KV rate-limit CAS hop** (`rate_limit.rs`):
  same-pod concurrent charges for one identity are queued per key and a leader
  applies the whole batch to one `KeyWindow` snapshot in arrival order, then
  performs one KV entry read and one create/update (CAS); per-request results,
  cumulative headers, violations/418 escalation and degradation fallback stay
  per request. A single `yield_now` lets already-runnable same-worker tasks
  enqueue before the leader reads (no timer/delay). Cross-pod CAS conflicts
  still retry on the whole batch. Test
  `shared_store_coalesces_concurrent_charges_into_one_cas_batch` proves 32
  concurrent same-key charges use 2 KV ops (entry + create) and return usages
  1..=32; existing multi-limiter and degraded-fallback tests pass. The hop is
  explicitly **kept** (not removed or locally cached) because it enforces the
  shared cross-replica quota.
- **`PlaceIntents` batch reservation**: audit confirmed the BFF already sends
  one ledger `SubmitBatch` per shard via `LedgerEnforcement::place_intents`
  (grouping by user shard) from `POST /demo/api/orders/batch`; the ledger
  `SubmitBatch` RPC is single-request and the ledger/order-system batch tests
  cover the batch path. The stale "one PlaceIntent RPC per order" note was
  removed from Still open rather than adding a redundant RPC.
- **Explicitly rejected/deferred**: single-order place+bind collapse still
  needs engine-side sequence preallocation or optimistic sequencing and was
  deferred as a protocol/engine change; target-status phase probes remain fresh
  for catalog truth (only entry-path open-gate caching is bounded); fsync
  durability policy is unchanged.

### Verification

`cargo test --manifest-path order_system/Cargo.toml --locked` passes 201 tests
plus drain (2 ignored); new tests cover symbol config TTL/invalidation, mark
cache TTL, rate-limit batching; existing close-only quote/place, reduce-only,
batch SubmitBatch and shared-store aggregation/degradation tests pass. Order
system fmt/clippy (`-D warnings`) pass.
