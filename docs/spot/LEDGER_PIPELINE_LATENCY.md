# Ledger pipeline latency — 2026-12-05

This measures the ledger-only order path end to end, not just write throughput:

1. intent commit → dispatcher detects work, claims the outbox, writes the engine and binds the
   sequence (`Open` in the ledger);
2. a crossing taker intent → engine fill → ingestor applies the fill to the maker in the ledger.

## Method

`ledger/tests/pipeline_latency.rs` starts one ledger voter (every-append WAL fsync), one engine
voter, the standalone dispatcher and a gRPC ingestor in one test process. It submits 20 resting
buys (1 ms status polling) and then 5 crossing sells, and reports p50/p99. It is marked `#[ignore]`
so the normal suite stays fast:

```sh
cd ledger
cargo test --test pipeline_latency -- --ignored --nocapture
```

Four configurations isolate the two changes:

- **baseline** — dispatcher polls every 25 ms; ingestor opens a fresh one-page `StreamEvents` stream
  per page.
- **await only** — dispatcher waits on `AwaitPending` (applied-sequence watch), ingestor still
  one-page.
- **persistent only** — dispatcher polls every 25 ms, ingestor keeps one long-lived stream
  (`--persistent-event-stream true`).
- **watch** — both changes enabled.

All modes use the same ledger and engine, a single node each, an every-append ledger fsync, and a
50 ms engine event `wait_ms`. Fill timing waits for the ledger ingestor to apply the maker fill.

## Results

Two runs on the same Mac used for the Raft comparison (M4, APFS); ranges cover
run-to-run variance:

| Mode | Place p50 / p99 | Fill p50 / p99 |
| --- | ---: | ---: |
| baseline | 41-43 / 47 ms | 41-49 / 62 ms |
| await only | **17-20 / 23-25 ms** | **37-42 / 45 ms** |
| persistent only | 43-47 / 50-52 ms | 48-54 / 66-72 ms |
| watch | 18-23 / 27 ms | 39-40 / 42-46 ms |

The placement result is stable: `AwaitPending` cuts p50 by ~55% and p99 by
~45-50%. Fill p50 is noisier because it includes the taker's claim, engine
write, bind and the ingestor's `ApplyEngineEvents` fsync. The 10 ms first retry
removed the old ~100 ms fill tail (p99 ~150 ms before the change); with
`AwaitPending` the dispatcher binds sooner, so the fill p99 falls further to
~42-46 ms. The persistent ingestor stream alone was neutral for this low-rate
workload.

## Interpretation

- **The watch is the real latency win.** The dispatcher no longer waits for the next 25 ms poll:
  the reservation commit signals the applied-sequence watch and the waiter returns immediately.
  The remaining ~17 ms is the intent commit, the replicated claim, the engine write and the bind —
  each durable ledger step is an fsync on this host.
- **The ingestor was already event-driven.** Its one-page stream long-polls the engine, so it did
  not pay a fixed polling interval. Keeping one stream open amortizes the stream setup and the
  linearizable anchor, but does not improve low-rate latency; it is opt-in for high event rates.
- **The fill tail was a retry default, not the read path.** A fill can be visible before the
  dispatcher's separate `BindOrder` lands, so the ingestor retried after 100 ms. The first retry is
  now 10 ms (exponential thereafter), removing the ~100 ms tail: fill p99 fell from ~150 ms to
  ~45-62 ms even in the polling modes.
- **No real-time guarantee.** The numbers are single-node and in-process; leader election, quorum
  loss, follower apply lag, snapshot install and fsync still set the tail. A watch removes the
  polling floor, not those costs.

## What changed

- `LedgerStateMachine` publishes its applied sequence on a `tokio::sync::watch` channel after every
  apply and snapshot install.
- `LedgerApi.AwaitPending` anchors an optional `min_seq` barrier once, then waits on that watch for
  a **claimable** outbox page (the same lease predicate as `ClaimOutbox`) or the wait deadline.
  `/metrics` exposes `ledger_await_pending_waits`, `_ready`, `_timeouts` and `_wakeups`;
  `ledger_wait_orders_*` (and the perp/delivery/options prefixes) count the BFF's event-driven
  `WaitOrders` watches.
- `WaitOrders` takes a versioned list of `{order_id, kind: Submit|Cancel|Amend, wait_ms}`
  predicates, waits on the same applied-sequence watch with a coherent `min_seq` barrier, and
  returns one `Option<OrderView>` per item in request order. It serves BFF single and batch waits
  with no polling loop; older ledgers return `Unimplemented` and the BFF falls back to adaptive
  `GetOrder`/`GetOrders` polling.
- The dispatcher uses `--await-pending-ms` (default 1000, 0 = off) while idle and falls back to
  `--poll-ms` when the ledger has no `AwaitPending` RPC. The spot dispatcher continues a wake with
  the preview page directly (`run_once_prefetched`) instead of issuing a second `PendingOutbox`
  peek, and perp/delivery/options dispatch groups commit completion in the same wake tick.
- The ingestor's first retry is 10 ms; `--persistent-event-stream true` keeps one
  `StreamEvents` stream, re-anchored at most every 10 s. `run_until` no longer
  sleeps `idle_wait_ms` after an empty page: the source's wait (long-poll,
  persistent stream, or HTTP) is the pacing, so a freshly committed event is
  not delayed by a second idle interval.

## Batch apply

`ApplyEngineEvents` and `SettleBatch` previously cloned the complete `LedgerState` so a failed page
could not leave earlier fills applied. On a 445k-order/445k-outbox cell that clone allocated roughly
1 GB and held the apply lock while it copied.

The batch path now applies in place with an undo journal of the touched accounts, holds, orders,
outbox records/leases, sequence bindings, terminal-index keys and seen fills. Terminal-order and
done-outbox pruning is deferred to commit, so rollback never has to reconstruct arbitrary pruned
history. A failed page restores the journal; a successful page prunes once.

Measured on the development host with `LEDGER_BENCH_ORDERS=445000 cargo bench --bench apply_batch`:

| Path | Time | Allocations | Bytes |
|---|---:|---:|---:|
| `ApplyEngineEvents`, one fill | ~0.79 ms | 15 | 7.4 KiB |
| `SettleBatch`, one fill | ~0.77 ms | 12 | 6.1 KiB |

`cargo bench --bench apply_batch -- --check` enforces ≤100 allocations and ≤1 MiB at the default
200k-order fixture, which would fail if the full-state clone returned.
