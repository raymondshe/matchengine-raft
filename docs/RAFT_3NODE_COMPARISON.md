# Bare-metal 3-node Raft comparison — 2026-12-05

**Update (2026-12-05):** the follow-up section implements the bounded WAL group
commit recommended below. The original measurements remain as the baseline.

Both services were run as native processes on the same Mac with OrbStack
stopped, three voters each, release builds from the same working tree, and the
same durable WAL policy (fsync every append). This isolates the Raft write path
from Kubernetes, ingress and the container network.

## Environment and method

| Item | Value |
| --- | --- |
| Host | MacBook Air M4 (`Mac16,12`), 10 cores, 24 GB, macOS 27.2.1, APFS |
| Engine | `matchengine-raft` release, HTTP `21001-21003`, gRPC `22001-22003` |
| Ledger | `ledger` release, API `7100-7102`, Raft `7200-7202`, status `7300-7302` |
| Raft | OpenRaft 0.10.2 in both, streaming `AppendStream` transport in both |
| Durability | engine `RAFT_WAL_FSYNC_MS=0` (every append); ledger default `--wal-sync true` |
| Client | one in-flight request per task, 500 requests per client, 20 warm-up |
| Engine API | `MatchEngineClient::write(Place)` — one resting order per Raft entry |
| Ledger API | `LedgerClient::submit(PlaceIntent)` — one reservation per command |

The engine client writes `Place` orders that rest on an empty opposite side, so
the measurement is the submit → Raft commit → apply → response path without
fills. The ledger client writes `PlaceIntent` reservations, which create the
hold, order intent and outbox record. Both are the per-order entry paths their
production clients use.

Same-host redirects: the ledger derives the leader's API port as `raft_port - offset`.
Kubernetes uses the uniform layout (offset 1); this same-host benchmark uses
`--api-port-offset 100 --status-port-offset 100` on every voter, so a load
generator may connect through any follower and the redirect names the leader's
own API/status port. `same_host_follower_redirect_uses_per_node_api_ports`
covers the 3-voter layout. The engine client discovers the leader's HTTP address
from Raft metrics and is unaffected.

## Single-command placement

One request at a time per client, so the engine produces one Raft entry per
order and the ledger's API coalescer groups only the commands already queued.

| Clients | Engine orders/s | Engine p50 / p99 | Ledger intents/s | Ledger p50 / p99 |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 102.6 | 9.2 / 15.6 ms | 100.2 | 10.4 / 15.5 ms |
| 8 | 567.8 | 14.9 / 18.5 ms | 408.5 | 19.8 / 28.2 ms |
| 32 | 1,963.0 | 16.0 / 22.9 ms | 1,845.7 | 16.8 / 25.6 ms |
| 64 | 2,910.6 | 21.5 / 38.4 ms | 3,811.8 | 16.6 / 26.2 ms |

Three fresh C=64 repeats, each 32,000 commands with distinct order ids:

| Run | Engine orders/s | Engine p50 / p99 | Ledger intents/s | Ledger p50 / p99 |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 2,911.5 | 21.4 / 40.6 ms | 3,556.5 | 17.8 / 24.3 ms |
| 2 | 3,107.4 | 20.1 / 37.1 ms | 3,468.4 | 17.9 / 26.6 ms |
| 3 | 3,177.5 | 19.3 / 40.6 ms | 3,559.5 | 17.9 / 24.3 ms |
| Median | **3,107** | ~20 / ~40 ms | **3,556** | ~17.9 / ~25 ms |

At C=64 the ledger is about 14% faster and has the better tail, because its
coalescer packs ~31 commands into one Raft entry (1,020 entries for 32,020
commands). At C=1 both commit ~100 entries/s with a 9-10 ms p50: the per-entry
cost is essentially identical.

## Batched placement

The engine's `/write_batch` sends one Raft entry per batch. The ledger's
`Submit` coalescer does the same automatically, capped at 128 commands.

| Service | Batch / clients | Throughput | Entries | Commands per entry |
| --- | --- | ---: | ---: | ---: |
| Engine `/write_batch` | 16 orders, C=64 | 33,098 orders/s | 2,069 batches/s | 16 |
| Engine `/write_batch` | 128 orders, C=64 | **357,135 orders/s** | 2,790 batches/s | 128 |
| Ledger `Submit` | C=64 | 3,556 intents/s | 1,020 / 32,020 | 31.4 |
| Ledger `Submit` | C=128 | 6,918 intents/s | 1,020 / 64,020 | 62.7 |
| Ledger `Submit` | C=256 | **13,558 intents/s** | 1,021 / 128,020 | 125.4 |
| Ledger `Submit` | C=512 | 13,516 intents/s | 2,021 / 256,020 | 126.7 |

The ledger saturated at ~13.5k intents/s once batches hit the 128 cap *before the
follow-up below* (the `entries_per_write=1` control still behaves this way).
The ledger's entry rate was pinned at
~110 entries/s in every row: `ledger/src/submit.rs` runs one writer loop that
awaits each `client_write` before draining the next batch, so every entry pays
its own WAL fsync. The engine's 64 concurrent `client_write` calls let its WAL
group entries into one append/fsync, reaching ~2,900 entries/s at C=64.

## Diagnostic: fsync vs serialization

Same ledger cluster, fresh data per mode, 32,000/128,000 commands:

| Ledger WAL mode | Clients | Intents/s | Entries | Entry rate |
| --- | ---: | ---: | ---: | ---: |
| every append (default) | 64 | 3,556 | 1,020 | ~110/s |
| `--wal-fsync-ms 1` | 64 | 3,085 | 1,021 | ~110/s |
| `--wal-fsync-ms 1` | 256 | 12,754 | 1,027 | ~110/s |
| `--wal-sync false` | 64 | 40,120 | 2,406 | ~3,015/s |
| `--wal-sync false` | 256 | 44,639 | 5,480 | ~1,910/s |

Removing fsync raises the entry rate from ~110/s to ~3,000/s, on par with the
engine's pipelined entry rate. A 1 ms periodic fsync does not help: APFS
`sync_data` costs ~9 ms here, and a serial writer has only one entry waiting in
each window. (After group commit, 10 ms becomes the knee for a bounded-loss
mode; see the fsync sweep below.) The durable bottleneck is therefore the serialized writer, not the
state machine or the Raft transport (both services already stream appends).

With the current 128-command batch cap, the durable ledger ceiling is
`~110 entries/s × 128 ≈ 14k intents/s`. Pipelining a bounded number of batch
writes — the engine's model — would let the ledger WAL group entries into one
fsync and move toward the no-fsync entry rate, i.e. `~3,000 × 128 ≈ 380k`
commands/s. That change relaxes the current global FIFO submit order,
so the ordering contract (BFF placements vs ingestor event pages) needs a
review before it is adopted. *(The follow-up below shows that
`client_write_many` preserves the FIFO order, so no relaxation was needed.)*

## Follow-up: WAL group commit (2026-12-05, #41f)

The serialized-writer ceiling above is removed. `ledger/src/submit.rs` now
drains up to `MAX_BATCH_COMMANDS = 128` already-queued commands into each
`LedgerCommand::Batch`, then submits up to
`LEDGER_SUBMIT_ENTRIES_PER_WRITE = 8` of those entries in one
`Raft::client_write_many` call. OpenRaft sends one core message and appends the
payloads at consecutive log indexes in payload order, so one WAL append and one
fsync cover every entry in the call. The writer dequeues in FIFO order, so the
log order is still the submission order; this does not relax the BFF placement
vs ingestor event-page ordering contract. `tests/submit_batch.rs` now proves
per-caller responses under concurrency and payload-order application, and the
`submit::tests` planner test proves FIFO grouping into several entries.

Only one call is in flight. The WAL holds its disk lock across the append and
fsync, so a second call cannot overlap the disk work; it only splits the queue
into more, smaller appends. A second in-flight call measured slower at every
concurrency tested (see the rejected variants below).

### Durable placement sweep

Fresh 3-voter cluster, every-append fsync, 250 commands per client:

| Clients | Before intents/s | After intents/s | After p50 / p99 |
| ---: | ---: | ---: | ---: |
| 1 | 100.2 | 107.0 | 9.0 / 15.8 ms |
| 8 | 408.5 | 444.6 | 18.1 / 24.8 ms |
| 32 | 1,845.7 | 1,845.9 | 16.4 / 29.6 ms |
| 64 | 3,811.8 | 3,606.6 | 17.1 / 30.7 ms |
| 256 | 13,558 | 13,299.1 | 18.8 / 35.3 ms |
| 512 | 13,516 | **26,545.0** | 18.5 / 34.8 ms |
| 1,024 | — | **34,183.6** | 26.0 / 49.6 ms |

The C=64 row is one sweep run; three fresh C=64 repeats with the new writer
measured 3,427.9 / 3,262.5 / 3,734.3 intents/s (median **3,427.9**, p50
16.8-19.6 ms) against the old median **3,556.5** (p50 ~17.9 ms). That is within
the host's ~4% spread: the change is neutral at C=64 and C=256, and a ~2x win
once enough clients fill multiple entries per append.

### Multi-entry control at C=512

| `entries_per_write` | Intents/s | p50 | Entries | Writes | Entries / write |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 15,064 | 33.4 ms | 1,022 | 1,022 | 1.00 |
| 8 (default) | **27,744** | 18.1 ms | 1,282 | 540 | 2.37 |
| 8 (repeat) | **27,722** | 18.2 ms | 1,275 | 526 | 2.42 |

The `entries=1` run is slightly above the old 13.5k/s (host spread and the
`client_write_many` one-payload shape); the 1.84x gain, and the 46% lower p50,
come from the 2.4 entries per append.

### Rejected variants

| Variant | C=64 | C=256 | C=512 | C=2,048 |
| --- | ---: | ---: | ---: | ---: |
| One call, 8 entries (adopted) | 3,525 | 13,507 | 26,842 | 46,842 |
| Two calls in flight, 8 entries | 2,495 | 9,258 | 21,398 | — |
| Eight calls in flight, 8 entries | 2,937 | 7,684 | — | — |
| Eight calls + `api_batch_linger_ms=1` | 3,067 | 10,770 | — | 38,922 |
| One call, 16 entries | — | — | — | 45,479 (C=1,024: 38,423) |
| One call, 32 entries | — | — | — | 44,696 |

At `api_batch_linger_ms=0` the core merges only the messages already queued
when it starts an append. Pushing a second call splits one queue into two
smaller appends and the WAL serializes them anyway; a 1 ms core linger merged
some of them but was still slower than one call. Entry windows above 8 added
apply latency without raising the durable append rate, so the default stays 8.

### Remaining headroom

The durable rate is now `entries_per_append x commands_per_entry x append_rate`.
At C=512 that is roughly `2.4 x 128 x 110 ~= 27k/s`. The next limit is the
number of commands available per append: `Submit` accepts one command per RPC,
so commands in flight equal clients. The `SubmitBatch` RPC below removes that
per-command limit. Raising `MAX_BATCH_COMMANDS` is a separate state-machine and
apply-cost measurement.

## Client batch submit (2026-12-05, #41b)

`SubmitBatch` accepts 1..=128 commands and returns one response per command in
request order. The server wraps them in one `LedgerCommand::Batch`, so the
caller's batch is one Raft entry (it may share the entry with other queued
work), one `client_write_many` payload and one WAL append. The edge rejects
empty batches, more than 128 commands, nested `Batch` commands and a
multi-command batch whose aggregate weight exceeds 256 before the batcher, so a
malformed batch costs no sequence. `LedgerClient::submit_batch_shared` follows
the same leader redirect and caching as `Submit`.

Fresh 3-voter cluster, every-append fsync, live gRPC `PlaceIntent`:

| Batch | Clients | Commands | Intents/s | p50 / p99 per RPC |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 64 | 32,000 | 3,594 | 17.8 / 24.5 ms |
| 64 | 1 | 64,000 | 7,524 | 9.2 / 14.2 ms |
| 64 | 8 | 128,000 | 28,816 | 16.9 / 26.6 ms |
| 64 | 32 | 131,072 | 91,545 | 21.5 / 40.5 ms |
| 64 | 64 | 131,072 | **159,190** | 24.1 / 41.8 ms |
| 128 | 1 | 64,000 | 14,430 | 7.8 / 14.9 ms |
| 128 | 8 | 131,072 | 47,366 | 21.5 / 37.6 ms |
| 128 | 32 | 131,072 | **155,144** | 24.4 / 45.9 ms |
| 128 | 64 | 262,144 | 151,627 | 49.2 / 156.4 ms |
| 128 | 128 | 262,144 | 160,679 | 96.6 / 134.4 ms |

At C=1 one 128-command batch costs one fsync and reaches 14.4k intents/s,
~144x the single-command C=1 rate; the p50 is the fsync. At C=32/batch=128 the
run wrote 534 entries through 86 appends for 131k commands (~1,524 commands per
append, ~102 appends/s), so the ledger is apply/encode-bound rather than
fsync-bound. The plateau at ~160k/s is within 2.2x of the engine's 357k orders/s
at 128 per `/write_batch`, while the ledger also updates holds, intents and the
outbox. C=32 is the better operating point: it reaches ~155k/s with a 45.9 ms
p99, while C=64 holds ~152k/s with a 156 ms p99.

The BFF's `/demo/api/orders/batch` now reserves all tickets with one
`SubmitBatch` RPC instead of N concurrent `Submit` calls, and
`/demo/api/orders/cancel/batch` records all cancels in one batch entry. Both are
covered end-to-end by the ledger-only BFF acceptance test.

### Fsync interval after group commit (2026-12-05)

Same 3-voter ledger, every-append vs periodic WAL fsync, C=32/batch=128
(131,072 commands). The batch and group-commit paths keep the append pipeline
full, so the periodic timer now matters:

| WAL fsync | Intents/s | p50 / p99 |
| --- | ---: | ---: |
| every append (`0`) | 145,796 | 25.8 / 53.4 ms |
| every 1 ms | 143,063 | 27.4 / 49.7 ms |
| every 5 ms | 179,288 | 21.4 / 39.3 ms |
| every 10 ms | **303,945** | **12.1 / 29.3 ms** |
| every 100 ms | 510,576 | 5.0 / 33.7 ms |

A 1 ms interval is below the ~9 ms APFS `sync_data` cost, so the fsync task is
always saturated and buys nothing. 10 ms is the knee for a bounded-loss mode:
~2.1x the durable rate with a ≤10 ms crash window and the best p99 in this
sweep. 100 ms is faster but trades a 100 ms window and a worse p99. The durable
default remains every append; `--wal-sync false` remains a lab-only mode.

## Conclusions

- Per-command at C=64: ledger **3,556 intents/s** vs engine **3,107 orders/s**.
  The ledger is ~14% faster with a better p99, thanks to server-side coalescing.
- Batched: engine **357k orders/s** at 128 per entry vs ledger **13.5k intents/s**
  at the 128-command cap before the follow-up. The gap was the ledger's serialized
  submit writer, not Raft replication or apply cost.
- Both are ~100 entries/s at C=1 with every-append fsync on this host; the
  engine's advantage is pipelining entries so one fsync covers many of them.
- Follow-up (same day, #41f): one `client_write_many` call now carries up to 8
  entries, so one fsync covers several entries while submission order is
  preserved. C=512 reached **26.5-27.7k intents/s** (1.84x the `entries=1`
  control) with p50 18.1 ms vs 33.4 ms, and C=1,024 reached 34.2k/s. C=64/256
  stayed within host noise. The next lever was a client-side batch submit RPC,
  not a writer pool.
- Follow-up (same day, #41b): `SubmitBatch` carries 1..=128 commands in one RPC
  and one Raft entry. C=1/batch=128 reached **14.4k intents/s** (one fsync per
  RPC), C=32/batch=128 reached **155k/s** at a 45.9 ms p99, and C=64/batch=64
  reached **159k/s**. That is within 2.2x of the engine's 357k orders/s while
  also maintaining holds, intents and the outbox.

## Reproduce

The engine live-write client is `match_engine/examples/bench_live.rs`; the
ledger client is `ledger/examples/bench_intents_live.rs`:

```sh
# engine, 3 voters, every-append fsync
RAFT_WAL_FSYNC_MS=0 ./match_engine/target/release/matchengine-raft \
  --id 1 --http-addr 127.0.0.1:21001 --data-dir /tmp/engine-bench
# repeat for ids 2/3 on 21002/21003, then:
curl -X POST 127.0.0.1:21001/init -H 'Content-Type: application/json' \
  -d '[[1,"127.0.0.1:21001"],[2,"127.0.0.1:21002"],[3,"127.0.0.1:21003"]]'
ENGINE_ADDR=127.0.0.1:21001 ENGINE_BENCH_CLIENTS=64 ENGINE_BENCH_PER_CLIENT=500 \
  ./match_engine/target/release/examples/bench_live

# ledger, 3 voters, every-append fsync. The same-host layout uses per-node
# API/status ports; the offsets make follower redirects name the leader's port.
./ledger/target/release/ledger --id 0 --api-addr 127.0.0.1:7100 \
  --raft-addr 127.0.0.1:7200 --status-addr 127.0.0.1:7300 \
  --api-port-offset 100 --status-port-offset 100 \
  --data-dir /tmp/ledger-bench --instance-prefix ledger --init \
  --members 0=127.0.0.1:7200,1=127.0.0.1:7201,2=127.0.0.1:7202
# repeat ids 1/2 on API 7101/7102 and Raft 7201/7202, with the same offsets,
# without --init, then:
./ledger/target/release/ledger-cli deposit --addr 127.0.0.1:7100 \
  --user 9001 --asset 2 --amount 1000000000
LEDGER_ADDR=127.0.0.1:7100 LEDGER_USER=9001 LEDGER_TARGET=12 \
  LEDGER_BENCH_CLIENTS=64 LEDGER_BENCH_PER_CLIENT=500 \
  ./ledger/target/release/examples/bench_intents_live
```
