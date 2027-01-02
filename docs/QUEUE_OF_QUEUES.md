# Queue-of-queues batching for the dispatcher and ingestor

Status: **submit coalescing implemented (2026-12-04, ledger wire 6); submit WAL
group commit implemented (2026-12-05, up to 8 entries per append); client
`SubmitBatch` + BFF batch place/cancel implemented (2026-12-05); dispatcher page
coalescing implemented (2026-12-05, `--batch-max`); applied-sequence watch
(`AwaitPending`) + ingestor persistence option implemented (2026-12-05);
ingestor batching remains design; PostgreSQL projector page/table batching
implemented (2027-01-02).**

## Context

Order entry is ledger-only: the BFF commits `PlaceIntent` and returns `202`; the
ledger dispatcher is the sole engine writer, and the ledger ingestor applies the
engine event stream back into the ledger. Both workers currently pay a Raft
entry (and a ledger event-apply) per unit of work:

- **Dispatcher**: `ClaimOutbox` returns a page of up to 128 records, then
  `run_once` does `for record in records { dispatch_one(record).await }` — one
  engine write **and** one `BindOrder` Raft entry per record, strictly serial.
- **Ingestor**: one `ApplyEngineEvents` Raft entry per engine event page (up to
  1,000 events). The state machine clones its state per page for atomicity, so
  page count, not event count, drives the cost.

The engine already accepts `MatchEngineRequest::Batch { requests }` (1–128
non-nested requests, one Raft entry, one WAL append/fsync, per-item responses
and continuous event ordinals). The ledger already has `BindOrders { engine_id,
binds }` (one Raft entry, pre-validated). The batch endpoint used both before
ledger-only entry; the background workers never adopted them.

Measured in the OrbStack lab (2026-12-04, ledger `arm64-v35`):

| Path | Current |
|---|---|
| Placement (intent-only, C=1) | 2.0 ms p50 / ~320 orders/s |
| Placement (intent-only, C=8) | 14.6 ms p50 / 465 orders/s |
| Placement (intent-only, C=32) | 89 ms p50 / 231 orders/s |
| Execution, 20 IOC (202 → terminal) | 344 ms p50 |
| Ledger WAL fsync | 4.9 ms every append / 0.8 ms none |

`walFsyncMs: 2` removed the per-request fsync wait, but the C=32/64 curve and
the serialized dispatcher still cap the system far below the engine's batch
capacity (227k orders/s for 128-order batches in the four-node benchmark). The
next limiting factor is **one Raft entry per unit of work**, on both workers.

Those placement numbers predate the submit coalescer and the ingress-controller
CPU fix below; they are kept as the v35 baseline.

## Implemented: server-side submit coalescing (2026-12-04)

The first slice needed no BFF or API-contract change: coalesce inside the ledger
API's `Submit` handler.

- `Submit` decodes the command and sends it over a bounded 4,096-slot `mpsc` to
  one writer task per node (`ledger/src/submit.rs`). The handler awaits its own
  oneshot reply, so a client still gets exactly its command's response.
- The writer drains up to `MAX_BATCH_COMMANDS = 128` **already-queued** commands
  into one `LedgerCommand::Batch`, then up to
  `LEDGER_SUBMIT_ENTRIES_PER_WRITE = 8` entries into one
  `Raft::client_write_many` call. OpenRaft appends the payloads at consecutive
  log indexes in payload order and the writer dequeues FIFO, so one WAL
  append/fsync covers several entries without relaxing submission order. It
  never waits to fill a batch: under light load the batch is the one command
  that arrived, so there is no added latency.
- A weight budget of 256 keeps bulk commands (event pages, binds) out of a
  placement batch: only light commands coalesce, so one huge `ApplyEngineEvents`
  entry cannot crowd out placements or vice versa.
- `Batch` apply recurses through `LedgerState::apply`, so every sub-command
  consumes its own sequence and produces its own response; the wrapper consumes
  none. `LedgerResponse.batch` carries the per-command responses and the gRPC
  server returns the sub-response, so clients never see the wrapper.
- Wire envelope 6 appends `Batch`; snapshot 6 is unchanged. Only a new leader
  writes a `Batch`, so a followers-first rolling upgrade is safe.
- `/metrics` exposes `ledger_submit_batches` (entries), `ledger_submit_commands`,
  `ledger_submit_writes` (append calls), `ledger_submit_max_entries` and
  `ledger_submit_max_write_commands` on the serving node (the leader's counters
  are the ones that matter).

Tests: `state::tests::batch_applies_each_command_with_its_own_sequence`,
`submit::tests::planner_fills_entries_in_dequeue_order` (FIFO grouping into
multiple entries), and `tests/submit_batch.rs` (concurrent durable placements
coalesce, `SubmitBatch` returns one response per command in order and rejects
bad edges, and a `client_write_many` call applies its payloads in submission
order).

Measured on the OrbStack lab with every-append fsync (durable default), live
gRPC `PlaceIntent`, one leader pod:

| Concurrency | Before | After |
|---:|---:|---:|
| 1 | 63.7 /s | 61.6 /s |
| 8 | 1,917 /s | 1,889 /s |
| 32 | 5,110 /s | 5,047 /s |
| 64 | 6,945 /s | **8,010 /s (+15%)** |

Below C=32 the per-entry fsync serializes the writer, so coalescing cannot help
there; the gain appears once the queue is deep enough to fill a batch. That is
the expected shape: this slice removes the *entry count* limit, not the fsync
limit. The 2026-12-05 follow-up removes the fsync limit too: one
`client_write_many` call carries up to eight entries, and a bare-metal 3-voter
every-append run measured 26.5-27.7k intents/s at C=512 (1.84x the one-entry
control, p50 18.1 vs 33.4 ms) and 34.2k/s at C=1,024, while C=64/256 stayed
within host noise. See `docs/RAFT_3NODE_COMPARISON.md`.

### Client batch submit (2026-12-05)

The `SubmitBatch` RPC accepts 1..=128 commands, wraps them in one
`LedgerCommand::Batch`, and returns one response per command in order. It
rejects empty, oversized, nested-`Batch` and over-weight requests before Raft,
so a bad batch costs no sequence. `LedgerClient::submit_batch_shared` follows
the leader redirect; the BFF's `/api/v1/orders/batch` now reserves every
ticket with one RPC and `/api/v1/orders/cancel/batch` records all cancels in
one entry. Partial-failure cleanup uses a batched `reject_intents`.

Measured on the bare-metal 3-voter every-append profile: 7.5k intents/s at
C=1/batch=64, 14.4k at C=1/batch=128, 28.8k at C=8/batch=64, 47.4k at
C=8/batch=128, **155k at C=32/batch=128** (p99 45.9 ms) and 159-161k at
C=64-128. At C=32/batch=128, 131k commands used 534 entries through 86 appends
(~1,524 commands per append), so the remaining cost is apply/encode rather than
fsync. The BFF batch routes are covered by the ledger-only acceptance test;
their in-cluster throughput has not been re-run since the change.

### Idle latency: applied-sequence watch (2026-12-05)

The dispatcher's 25 ms idle poll was the last fixed latency floor on placement.
`LedgerStateMachine` now publishes its applied sequence on a `tokio::sync::watch`
after every apply/snapshot install; the read-only `AwaitPending` RPC anchors an
optional `min_seq` barrier once, then waits for a **claimable** outbox page on
that watch (the same lease predicate as `ClaimOutbox`) or the deadline. The
dispatcher uses `--await-pending-ms` (default 1000, 0 = off) while idle and
falls back to `--poll-ms` on a ledger without the RPC.

The ingestor's first retry is now 10 ms instead of 100 ms, because the normal
fill-before-bind race was adding a 100 ms tail. `--persistent-event-stream true`
keeps one `StreamEvents` stream (re-anchored every 10 s); it is opt-in because
the default one-page stream already long-polls and measured neutral at low
event rates.

In-process pipeline (one ledger voter + one engine voter + dispatcher +
ingestor, every-append ledger fsync), p50/p99:

| Mode | Place | Fill |
| --- | ---: | ---: |
| baseline (poll 25 ms, one stream/page) | 41-43 / 47 ms | 41-49 / 62 ms |
| `AwaitPending`, one stream/page | **17-20 / 23-25 ms** | **37-42 / 45 ms** |
| poll 25 ms, persistent stream | 43-47 / 50-52 ms | 48-54 / 66-72 ms |
| both | 18-23 / 27 ms | 39-40 / 42-46 ms |

The watch is the placement win; the persistent stream alone was neutral on this
low-rate workload. See `docs/spot/LEDGER_PIPELINE_LATENCY.md` and
`ledger/tests/pipeline_latency.rs` (ignored; run with `--ignored --nocapture`).

End-to-end BFF placement, measured in-cluster with `fortio` against the `orders`
Service ClusterIP (10 s, keep-alive, `X-Demo-Action: submit`, IOC buy 1.2, one
BFF replica unless noted):

| Concurrency | Orders/s |
|---:|---:|
| 1 | 220 |
| 8 | 844 |
| 32 | 2,795 |
| 64 | 4,244 |
| 128 | 6,752 |
| 128, two BFF replicas (HPA) | **8,907** |

These are not comparable to the earlier ingress numbers in
[`ORDER_SYSTEM_BENCH.md`](./ORDER_SYSTEM_BENCH.md): the single ingress-nginx
controller had a 100m CPU request and capped even a trivial `GET /api/v3/time`
at ~800 rps, then degraded to ~275 rps at C=32. The controller now requests one
CPU, and the in-cluster generator bypasses the proxy hop. The BFF remains the
next tier: it reads `symbol_config` from the engine per placement, and the HPA
doubling the replica count nearly doubles the aggregate rate.

### Quarantine must not punish a burst

The burst exposed a dispatcher policy bug: a record was quarantined when its
ledger sequence fell 100k behind the head, but a placement burst pushes *every*
healthy queued record past that window. The v37 dispatcher marked ~325k
never-dispatched intents `Unknown` and retained their holds.

A record is now quarantined only when the replicated `attempts` count shows an
earlier claim (`ClaimOutbox` increments it), i.e. a dispatcher may already have
written to the engine and the dedupe key may have been evicted. A first claim
dispatches normally no matter how far behind the head the record is. The claim
count lives in snapshot v6, so a dispatcher restart keeps the evidence; the
engine submission lookup still recovers a retained write before quarantining.
`tests/dispatch_e2e.rs` covers both sides: a pre-claimed stale record is
quarantined after a definite lookup miss, and a never-claimed stale record still
reaches the engine.

## Implemented: PostgreSQL projector write batching (2027-01-02)

The same two-level batching principle now applies to the spot and perp
PostgreSQL projectors. Each projector owns one stream, so its L0 lane is a
bounded accumulator of feed pages. The L1 lanes are the destination tables:
repeated row keys collapse to the final value and ledger sequence before the
writer runs.

- The projector loop fetches pages ahead of the commit and accumulates them up
  to `--commit-max-entries` (1024), approximate `--commit-max-bytes` (4 MiB) or
  `--commit-max-age-ms` (1000). The ledger remains the durable queue: a crash
  or reconnect drops only in-memory pages and the checkpoint stays behind, so
  they are fetched again.
- Feed pages were averaging only ~6-10 entries per checkpoint update in the lab
  despite `--batch-size 512`. The age bound intentionally trades a little
  projection freshness for a much larger transaction; order entry never reads
  this database.
- Journal, entry and fill rows use multi-row inserts. Mutable current-state and
  history rows use one `jsonb_populate_recordset` upsert per table lane per
  bounded 500-row chunk, with explicit deletes for tombstones. A batch still
  commits the rows, journal and checkpoint in one transaction under the stream
  advisory lock.
- The spot and perp fill tables gain an order-sequence index for the
  `myTrades?orderId=`/`userTrades?orderId=` path, which previously scanned the
  user's complete fill history when filters selected one order.

This is not an order-entry queue: backpressure is the bounded accumulator and
the database transaction, and at-least-once refetch is safe because the
checkpoint and journal payload hash make projection idempotent.

## Problem

When the producer (BFF intents, engine events) outruns the Raft write path, the
queue between them is implicit and serial:

```
producer ──► (unbounded growth or backpressure) ──► one Raft entry per item
```

That has three costs:

1. **Fixed cost per entry.** Each entry pays a Raft round trip, an append (and,
   with durable fsync, a flush) and a state-machine apply. Small entries waste
   all three.
2. **No coalescing under load.** More concurrency means more entries, not
   bigger ones, so throughput saturates and latency queues linearly.
3. **Head-of-line blocking across targets.** One slow target delays every other
   target's work in the same serial loop.

## Goals

- Coalesce ready work into bounded batches so one Raft entry covers many orders
  or events.
- Decouple producers from the writer with explicit, bounded queues and real
  backpressure — never drop order/event data.
- Preserve per-target FIFO ordering, at-least-once delivery and exactly-once
  effects (idempotency keys + idempotent ledger commands).
- Keep batch size, age and memory bounded and observable.
- Require no wire change **for the dispatcher and ingestor slices**: the engine
  `Batch` and ledger `BindOrders` / `ApplyEngineEvents` commands already exist.
  (The submit coalescer, the first implemented slice, appended `Batch` as wire
  envelope 6.)

## Non-goals

- Changing the BFF's placement contract (it stays `PlaceIntent` + `202`).
- Multi-symbol batching: a target is one symbol, and the engine `Batch` is
  single-symbol.
- Dropping, sampling or reordering messages for latency.
- Replacing the outbox or the event cursor; the ledger remains the durable
  queue of record.

## Design: queue of queues

Two levels, each with a single responsibility:

- **L0 — lane queues.** One bounded queue per key: one lane per ledger target
  (symbol) for the dispatcher, one lane per target for the ingestor. Producers
  push here; the queue is the backpressure point.
- **L1 — batch ring.** The batcher drains lanes into *batches* (pages), which
  the writer turns into one Raft entry each. L1 is also bounded, so a slow
  writer stops the batcher, which stops draining L0, which stops the producers.

```
             L0 lanes (bounded)                 batcher                L1 (bounded)          writer
BFF intents ─► ledger outbox ─► claim page ─► [target A] ─┐
                                              [target B] ─┼─► round-robin ─► [batch] ─► one engine Batch
                                              [target C] ─┘   size/age/bytes          + one BindOrders
                                                                                        (one Raft entry each)

engine StreamEvents ─► page reader ─► [target A pages] ─┐
                                      [target B pages] ─┼─► coalescer ─► [batch] ─► one ApplyEngineEvents
                                      [target C pages] ─┘   pages/events/age        (one Raft entry)
```

Why two levels instead of one queue:

- A single FIFO would mix targets; a batch containing two targets cannot use
  the single-symbol engine `Batch` or the per-target `ApplyEngineEvents`, and
  one slow target would block the rest.
- Per-key lanes let the batcher rotate keys (fairness), cap per-target batch
  size, and apply per-target backpressure without a global lock.
- The L1 ring is the unit of Raft write; bounding it bounds in-flight memory and
  the retry granularity.

### Core abstraction

```rust
/// Bounded per-key ingress plus a bounded batch ring.
struct QueueOfQueues<K, T> {
    lanes: HashMap<K, BoundedSender<T>>,
    batches: BoundedSender<Batch<K, T>>,
    policy: BatchPolicy, // max_items, max_bytes, max_age
}

impl<K, T> QueueOfQueues<K, T> {
    /// Never drops: awaits capacity (backpressure to the producer).
    async fn push(&self, key: K, item: T) -> Result<(), Closed>;

    /// Drains ready lanes round-robin into one batch.
    /// Returns None when nothing is ready.
    async fn next_batch(&self, max: usize) -> Option<Batch<K, T>>;
}
```

The writer is a single task per worker process (not per target): it owns the
ordering of Raft writes and can serialize ledger commands deterministically.

**Flush policy.** A batch is sealed when any bound is hit:

- `max_items` (dispatcher: 128 orders; ingestor: `max_events`),
- `max_bytes` (encode size, e.g. 256 KiB, to bound memory and gRPC frames),
- `max_age` (2–5 ms; bounds added latency under light load),
- or when the lanes are drained (drain mode).

Defaults: dispatcher `max_items=128`, `max_age=2 ms`, lane capacity 256;
ingestor `max_events=4,000` (4 pages of 1,000), `max_age=2 ms`.

### Dispatcher

Implemented behind `--batch-max N` (default 1 = per-record; 128 is the engine
`Batch` cap). A claimed page is grouped by target and chunked at N:

1. `ClaimOutbox` (already one replicated write) returns up to 128 records for
   all targets.
2. Group by `target`; push each record into that target's lane, preserving the
   claim order.
3. The batcher takes up to 128 records **from one target** and builds
   `MatchEngineRequest::Batch` from their engine requests (`Place`, `Cancel`,
   `Amend`; no nested batches). The engine response returns per-item sequences
   and events in request order.
4. Build the ledger follow-up in **one** entry:
   - `BindOrders { engine_id, binds }` for every accepted item, and
   - the per-item `BindAndFinish`, `RejectOrder`, `ConfirmAmend`/`BindOrder`
     commands, all inside the same `LedgerCommand::Batch` (so they share the
     entry even before a batched finish variant exists).
5. Ack the outbox records (the bind/finish command already marks them done).

Tests: `tests/dispatch_batch.rs` proves one engine entry and one ledger entry
for a page mixing a rest, an IOC terminal, and a FOK rejection.

Ordering: the engine `Batch` applies sub-requests in order, and each target's
lane is FIFO, so per-order command order is preserved. A cancel that follows a
place in the same batch sees the placed order.

Failure handling:

- **Transport error** (unknown outcome): retry the whole batch. The deterministic
  keys (`intent:<id>`, `cancel:<id>`, `amend:<id>`) make the engine dedupe the
  retry; the ledger bind is idempotent.
- **Per-item rejection** (FOK, post-only, stop cross): the item's response says
  so; reject that intent and release its hold. Other items in the batch are
  unaffected.
- **Partial bind conflict**: `BindOrders` pre-validates, so a bad bind fails that
  sub-command; the dispatcher retries each bind individually. The page's other
  finish/reject sub-commands still apply. This path should be rare (duplicate
  worker).

`BindAndFinish` is currently single-item. The design considered
`FinishOrders { engine_id, finishes: Vec<(OrderId, u64, OrderState)> }`, applied
in one entry with the same pre-validation and idempotence as `BindOrders`. It is
**not adopted**: the page's finishes and rejections already ride in the same
`LedgerCommand::Batch` as `BindOrders`, so the execution path already keeps one
entry per page; a new enum variant would bump the ledger wire for only a
sub-command-count reduction, not the entry count.

Why this is the first slice: it removes the serial engine write + per-order bind,
needs no protocol change, and is where the one-by-one loop is explicit.

### Ingestor

The gRPC `StreamEvents` page (1–1,000 events) is the L0 item:

1. The reader pulls a page and pushes it to the target's lane.
2. The coalescer takes up to 4 pages (or `max_events` / `max_bytes`) of the same
   target and concatenates their events **in page order**.
3. One `ApplyEngineEvents { target, engine_id, events }` entry applies the whole
   batch; the cursor is the last `(log_index, ordinal)` and is stored in the same
   entry (existing contract).
4. The cursor advances only when the batch applies, so a crash replays from the
   last committed cursor.

This amortizes the per-entry Raft cost **and** the per-page state clone the
ledger currently pays. It does not change event semantics: events are keyed by
`EventId`, and replay/dedupe are unchanged.

Bounds and failure:

- Never mix targets in one command (the command is per target).
- A stale cursor (the engine window moved past it) stays fatal: close the
  target gate and stop, as today.
- A bad event fails the whole batch without partial apply; the cursor does not
  advance and the page is retried/reported.
- The reader stops pulling when the lane is full; gRPC flow control propagates
  the backpressure to the engine stream.

### Backpressure policy

- L0 and L1 are bounded; `push` awaits capacity. Nothing is dropped for orders
  or events.
- The dispatcher stops claiming when the lanes are full, so the claim lease is
  not held idle (leases expire and another worker could take over).
- The ingestor stops reading pages when the lane is full; the server's streaming
  flow control is the natural brake.
- Per-target fairness: round-robin over non-empty lanes; a busy target cannot
  starve another.
- Admission can still be applied at the edge (the BFF/engine limits); the queue
  is the last line, not the first.

### Consistency and crash windows

| Crash point | Recovery |
|---|---|
| After `PlaceIntent`, before dispatch | Outbox record is pending; dispatcher (any replica) claims and submits. |
| After the engine `Batch` commit, before the ledger bind | Retry the batch; the engine dedupes by key; `BindOrders` is idempotent. |
| After the bind, before the outbox ack | Retry; the bind is idempotent and the outbox state is `Done`, so the dispatcher skips it. |
| After `ApplyEngineEvents`, before the cursor is observed | The cursor is committed in the same Raft entry; replay starts after it. |
| Mid-batch process kill | The entry is either committed or not; no partial apply. The lane contents are re-derived from the outbox/cursor, not from memory. |

At-least-once delivery plus deterministic keys and idempotent ledger commands
gives exactly-once effects. The lane queues are **not** durable: they only hold
work that is already durable in the outbox or the event window, so a crash
loses no committed source of truth.

### Sizing

| Knob | Default | Rationale |
|---|---|---|
| Dispatcher `max_items` | 128 | Engine `Batch` cap; one state-machine apply. |
| Dispatcher `max_age` | 2 ms | Bounds added latency when idle. |
| Dispatcher lane capacity | 256 | Two batches; ~0.5 MiB per target at ~1 KiB/order. |
| Ingestor `max_events` | 4,000 | Four 1,000-event pages; bounds entry size and clone cost. |
| Ingestor `max_bytes` | 256 KiB | gRPC/app frame and memory guard. |
| Ingestor `max_age` | 2 ms | Freshness bound under light load. |
| L1 ring | 4 batches | Bounded in-flight writes and retry unit. |

These are starting points; the load test tunes `max_items` against p99 latency.

### Observability

Per worker, per target:

- `qoq_lane_depth{target}`, `qoq_batch_size` (histogram),
- `qoq_flush_age_ms`, `qoq_flushes_total`, `qoq_backpressure_total`,
- `dispatcher_batch_send_ms`, `dispatcher_bind_batch_size`,
- `ingestor_pages_coalesced`, `ingestor_events_per_apply`,
  `ingestor_apply_ms`, `ingestor_cursor_lag_events`.

The existing `/metrics` endpoint can carry these counters; the console can show
lane depth and last flush age per target.

### Test plan

- **Determinism**: replay the same input with batch sizes 1/8/64/128 and assert
  identical sequences, events and ledger state.
- **Ordering**: place → cancel and place → amend in one batch; assert the
  expected per-item outcomes.
- **Crash windows**: kill between engine commit and bind, between bind and ack,
  and between apply and cursor read; restart and assert no duplicate order and
  no stuck hold.
- **Backpressure**: a stalled ledger follower makes the lane full; assert the
  producer blocks and no item is dropped.
- **Fairness**: one hot target plus one idle target; both make progress.
- **Terminal race**: a no-fill IOC inside a batch is finished in the same bind
  entry; no `open` order after the ingestor catches up.
- **Load**: 10k orders through the dispatcher; assert engine entries/order
  ≈ 1/128, ledger bind entries/order ≈ 1/128, and p50/p99 under the current
  single-write path.
- **Ingestor soak**: 1M events across 4 pages/batch; assert cursor continuity
  and no gap notices.

### Rollout

0. **Submit coalescing + WAL group commit + `SubmitBatch` (done, wire 6).**
   The ledger API batches already-queued `Submit` commands into one `Batch`
   entry, up to eight entries ride one `client_write_many` append/fsync in FIFO
   order, and `SubmitBatch` lets a caller send 1..=128 commands as one RPC and
   one entry. The BFF batch place/cancel routes use it. `AwaitPending` and
   `--await-pending-ms` are a read-only RPC plus a worker flag; a ledger without
   the RPC falls back to polling, so no voting-member wire change is required.
1. **Dispatcher batch (no protocol change).** Add `--batch-max` / `--flush-ms`
   with defaults `1` / `0` (off). Enable in the lab, compare entries/order and
   execution latency.
2. **`FinishOrders`** ledger command; switch the no-fill path to the batch.
3. **Ingestor coalescing** behind `--apply-max-events` / `--apply-max-age`.
4. Remove the per-item fallbacks once the batch path has soaked.

No wire or snapshot change is required for steps 1 and 3; step 2 is an appended
ledger command and follows the existing "append variants, roll workers off"
rule.

### Open questions

- Should `max_age` be 1 ms for the dispatcher (tighter execution latency) and
  5 ms for the ingestor (fewer entries), or a single shared default?
- How does batching interact with `walFsyncMs`? Bigger entries reduce fsync
  count further; measure 2 ms vs 10 ms with batches of 128.
- Should the dispatcher batch **across** targets when their engine addresses
  share a leader? No: the engine `Batch` is single-symbol; keep per-target.
- Does `BindOrders` need a size cap at the command level (currently the BFF
  sends 64)? Set 128 to match the engine batch.
- The C=32/64 placement collapse was two things: the starved single ingress
  controller and the per-entry WAL fsync. Direct in-cluster placement now
  scales to 6,752 orders/s at C=128 on one BFF replica. The remaining placement
  cost is the per-order `symbol_config` read and the BFF's own CPU.
