# Market-data WebSocket fan-out stress — 2026-11-30

## Scope and method

Measured on a **Mac16,12 (Apple M4), 10 logical CPUs, 24 GiB RAM**, running
**Darwin 27.2.0 / arm64** with stable Rust **1.93.1**. The shell FD soft limit was
1,048,576 (`kern.maxfilesperproc` 92,160); `somaxconn` was 128 and the ephemeral
port range was 49,152–65,535. System memory was 75% free before the runs and 74%
after the largest fan-out runs.

`ws_fanout` starts the service and all load-generator clients in one process. Each
client subscribes to one `eurusd@bookTicker` stream over loopback. The source is a
synthetic channel, not Aeron/NATS or an engine. Per-connection queue and broadcast
capacity are 4,096; snapshot depth is 20. Client JSON decoding is included in the
measured process CPU.

Two modes were measured:

- **terminal/default:** `terminal_conflation_ms=100`,
  `terminal_max_frames_per_second=2000`, with the original 200 ms subscription
  settle and 250 ms drain.
- **exact:** both terminal settings are `0`. This mode waits for a SUBSCRIBE ack
  from every client and drains until every client counts every offered update or
  30 seconds expires. It removes time/budget conflation, but the production
  latest-value forward task still skips queued older BBO values when a receiver
  falls behind; “exact” therefore does not promise lossless delivery under
  overload.

Benchmark-only changes in `market_data_system/benches/ws_fanout.rs`:

- added `--exact`, explicit mode/config output, the exact-mode subscription-ack
  barrier and bounded drain;
- aggregate client errors, EOFs, join errors and close codes instead of losing
  the run to a client-task panic;
- made the default benchmark budget explicitly 2,000 frames/s, matching the
  standalone terminal default (the old `Config::for_test` value was 1,000).

No production or matching/order semantics were changed.

## Fan-out commands

Build once:

```sh
PATH=/opt/homebrew/bin:/Users/raymond/.cargo/bin:/Users/raymond/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$PATH \
  cargo bench --manifest-path market_data_system/Cargo.toml \
  --bench ws_fanout --bench ws_soak --no-run
```

The optimized binary was run directly under `/usr/bin/time -l`; a one-second
external sampler recorded process FDs, established TCP sockets, RSS and CPU.
`BIN` below is
`market_data_system/target/release/deps/ws_fanout-00fec444fc7db7b4`.

```sh
/usr/bin/time -l "$BIN" --clients 256  --updates 20000 --rate 2000
/usr/bin/time -l "$BIN" --clients 1024 --updates 20000 --rate 2000
/usr/bin/time -l "$BIN" --clients 2048 --updates 20000 --rate 2000

/usr/bin/time -l "$BIN" --clients 256  --updates 1000 --rate 100 --exact
/usr/bin/time -l "$BIN" --clients 1024 --updates 500  --rate 50  --exact
/usr/bin/time -l "$BIN" --clients 2048 --updates 250  --rate 25  --exact

# Higher-rate boundary probes (strict drain timed out):
/usr/bin/time -l "$BIN" --clients 256  --updates 5000 --rate 500 --exact
/usr/bin/time -l "$BIN" --clients 1024 --updates 1000 --rate 100 --exact
```

## Fan-out results

Wall/CPU/RSS are for the whole benchmark process, including connection setup and
shutdown. Aggregate frames/s uses the timed feed window, as in the original
benchmark. All rows had zero client errors, EOFs, join errors and close frames.

### Terminal/default, 20,000 updates at 2,000/s

| Clients | Total wall | Feed wall | Drain | Frames/client | Aggregate frames/s | User/sys CPU | Peak RSS | Peak FDs |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 256 | 11.61 s | 10.006 s | 252 ms | 100.0 | 2,559 | 3.91 / 7.60 s | 25.59 MiB | 568 |
| 1024 | 11.67 s | 10.001 s | 252 ms | 100.0 | 10,239 | 11.93 / 22.00 s | 54.91 MiB | 2,104 |
| 2048 | 11.76 s | 10.000 s | 252 ms | 102.0 | 20,889 | 15.65 / 26.85 s | 95.95 MiB | 4,152 |

The 100 ms window yields about 10 frames/client/s; the small 2048 overrun is a
window-boundary effect. These rows measure terminal display conflation, not raw
fan-out capacity.

### Exact, clean drains

| Clients | Updates / rate | Total wall | Feed wall | Drain | Frames/client | Aggregate frames/s | Complete clients | User/sys CPU | Peak RSS | Peak FDs |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 256 | 1,000 / 100/s | 12.85 s | 9.991 s | 11.7 ms | 1,000.0 | 25,622 | 256/256 | 2.39 / 5.74 s | 25.47 MiB | 568 |
| 1024 | 500 / 50/s | 11.44 s | 9.981 s | 11.8 ms | 500.0 | 51,296 | 1024/1024 | 3.62 / 9.41 s | 55.12 MiB | 2,104 |
| 2048 | 250 / 25/s | 11.54 s | 9.962 s | 22.2 ms | 250.0 | 51,395 | 2048/2048 | 3.91 / 10.11 s | 94.75 MiB | 4,152 |

**The 2048-client exact run completed and fully drained:** 512,000/512,000
frames, 2,048/2,048 clients complete, no errors or closes. Exact rates were
intentionally reduced as connection count rose; this is not a constant-load
scaling curve or a maximum-capacity result.

### Higher-rate exact boundary probes

| Clients | Rate | Total wall | Delivered / offered | Complete clients | Drain | Result |
|---:|---:|---:|---:|---:|---:|---|
| 256 | 500/s | 41.36 s | 1,279,864 / 1,280,000 (99.9894%) | 122/256 | 30.002 s | timed out; no errors/closes |
| 1024 | 100/s | 41.44 s | 1,023,924 / 1,024,000 (99.9926%) | 948/1024 | 30.001 s | timed out; no errors/closes |

Before the ack barrier, a fixed 200 ms subscribe delay also lost the first update
for many clients, even at 100/s. The barrier removed that startup loss. The
remaining higher-rate misses are consistent with latest-value `try_recv`
coalescing under scheduling pressure. No client close codes or transport errors
were observed; `ws_fanout` does not sample the server's broadcast-lag counter.

**2026-12-03 follow-up:** the terminal forwarder no longer drops a conflated or
budget-denied latest value. It holds the newest payload and flushes it at the
conflation deadline or the next frame-budget refill (see #19 and the MDS-I13
regression tests), so a quiet market cannot leave a terminal stale. These runs
predate that change; the delivered/offered counts above remain historical.

## Four-stream steady soak

The in-process `ws_soak --mode local --clients 1024 --streams 4 --duration 30
--rate 5000` attempt initially connected all 1,024 clients, but its source only
emits BBO messages and then ends. With no further frame to wake `ws.next()`, the
driver exceeded its 30 s duration; SIGTERM was sent during the stall, and it
recorded **162 s** elapsed with 308,423 frames, **768 client errors / 768 other
closes**, zero depth gaps and zero reconnects. Service samples showed
`queue_peak=0`, `broadcast_lag=0`,
`close_code_1013=0` and `gaps=0`. Peak driver RSS was 71.17 MiB and 2,106 FDs.
This is a harness/source-lifetime limitation, not a successful 1,024-client soak.

A complete local four-stream soak was then run without changing the harness:

- temporary Python channel-to-JSONL generator, **2,000 messages/s for 35 s**,
  three symbols, each sequence carrying BBO, depth delta, trade and 1 s bar;
- standalone `matchengine-marketdata` on `127.0.0.1:24814`, queue 1,024,
  terminal conflation 100 ms, budget 2,000/s, ping 1 s;
- existing `ws_soak` in `remote` mode against that loopback service, **256
  clients × 4 streams**, 30 seconds.

Exact local commands (the temporary generator and wrapper lived under
`/private/var/folders/mk/qnkcydv94wj4dkjns3s0h72h0000gn/T/opencode/ws-stress-2026-11-30/`):

```sh
ROOT=/private/var/folders/mk/qnkcydv94wj4dkjns3s0h72h0000gn/T/opencode/ws-stress-2026-11-30
python3 "$ROOT/generate_multistream.py" --dir "$ROOT/multistream-feed" --rate 2000 --duration 35 &
market_data_system/target/release/matchengine-marketdata \
  --addr 127.0.0.1:24814 \
  --symbol eurusd:1:EUR:USD --symbol gbpusd:2:GBP:USD --symbol btcusdt:3:BTC:USDT \
  --market-data-log "$ROOT/multistream-feed/eurusd.jsonl" \
  --market-data-log "$ROOT/multistream-feed/gbpusd.jsonl" \
  --market-data-log "$ROOT/multistream-feed/btcusdt.jsonl" \
  --max-connections 1028 --max-streams 8 --queue 1024 \
  --terminal-conflation-ms 100 --terminal-max-frames-per-second 2000 \
  --ping-secs 1 --pong-timeout-secs 10 --snapshot-levels 20 &

market_data_system/target/release/deps/ws_soak-552bf89e760a04c5 \
  --mode remote --phase steady --clients 256 --streams 4 --duration 30 \
  --rate 2000 --label multistream-256x4 \
  --ws-url ws://127.0.0.1:24814/ws \
  --metrics-url http://127.0.0.1:24814/metrics \
  --out /private/var/folders/mk/qnkcydv94wj4dkjns3s0h72h0000gn/T/opencode/ws-stress-2026-11-30/soak-multistream-256.jsonl
```

| Metric | Result |
|---|---:|
| Client frames | 2,710,924 |
| Aggregate client frames/s | 90,364 |
| Frames/client | 10,589.5 |
| Depth sequence gaps / reconnects / errors | 0 / 0 / 0 |
| Close 1013 / other / policy | 0 / 0 / 0 |
| Service messages at 30 s | 60,811 (~2,000/s after warm-up) |
| Frames encoded | 2,709,644 |
| Queue depth peak / queue high-water | 8 / 15 (cap 1,024) |
| Broadcast lag / slow closes / service gaps | 0 / 0 / 0 |
| Terminal conflated / throttled | 266,858 / 0 |
| Resyncs | 3 (initial reset snapshots, one per symbol) |
| Framing CPU total / mean | 87.42 ms / 32.3 ns per encoded frame |
| Driver wall / user+sys / peak RSS | 30.03 s / 8.31+4.77 s / 17.08 MiB |
| Service sampled peak RSS / FDs | 25.98 MiB / 314 |

## Resource safety and limitations

- Peak fan-out process usage was **4,152 FDs**, **4,096 established loopback TCP
  endpoints** and **95.95 MiB RSS** at 2,048 clients. This is far below the
  effective process FD limit; each in-process connection accounts for a client
  and server socket.
- System file usage stayed around 8.4k–10k against `kern.maxfiles=184320`.
  There were no swaps, OOMs, bind failures or ephemeral-port exhaustion; no
  established sockets or TIME_WAIT sockets remained at the end.
- The successful soak kept all 256 connections and bounded queues; the failed
  local 1,024-client attempt did not show memory/FD/port saturation.
- All results are single-process or single-host loopback measurements with
  synthetic input. They exclude Aeron/NATS ingestion, real network latency,
  packet loss, multiple service processes, engine load, production TLS/auth and
  multi-host fabric behavior. BBO fan-out is not sequenced-depth delivery.
- Client and server share the same 10 CPUs in `ws_fanout`; reported CPU includes
  both. The exact probes are conservative points, not a measured production
  ceiling.

## Conclusions and next steps

1. Thousands of loopback WebSocket connections are practical on this host:
   2,048 default-terminal clients completed at 2,000 input updates/s, and 2,048
   exact clients completed at 25 updates/s with every frame delivered.
2. Default terminal behavior caps useful BBO delivery near 10 frames/client/s,
   independent of the 2,000 updates/s offer. Exact mode exposes substantially
   more delivery, but latest-value coalescing remains a loss mechanism under
   higher scheduling pressure.
3. Add a read deadline/periodic wake-up to local `ws_soak` and make its local
   source emit all subscribed stream types before using it for long soak gates.
4. For a capacity knee, run a fixed aggregate-delivery sweep (for example 50k,
   100k and 200k frames/s) at 2,048 clients, with the load generator in a separate
   process. Repeat with Aeron/NATS ingestion and real network transport before
   sizing production.

## Verification

```sh
cargo fmt --manifest-path market_data_system/Cargo.toml --all -- --check
cargo clippy --manifest-path market_data_system/Cargo.toml --all-targets -- -D warnings
cargo test --manifest-path market_data_system/Cargo.toml
```

All passed: format, Clippy with warnings denied, and **54 tests**. The release
bench build emitted an unrelated unused-`handler` warning in
`match_engine/src/network/grpc/server.rs`; that file was not changed. No commit
was made.

## 2026-12-01 follow-up: multiplexed forwarder and 4,096-client exact run

The production session now runs **one multiplexed `StreamMap` forward task per
connection** instead of one task/receiver per `(connection, stream)`, and the
registry enforces a 16,384-receiver process budget. The fan-out benchmark was
updated to size its connection/subscription/queue budgets for the requested
tier.

Command:

```sh
cargo bench --manifest-path market_data_system/Cargo.toml \
  --bench ws_fanout -- --clients 4096 --updates 100 --rate 5000 --exact
```

Result on the same Mac16,12 host (single process, loopback, 4,096 clients × one
`eurusd@bookTicker` stream):

| Clients | Updates | Mode | Feed wall | Drain | Frames/client | Aggregate frames/s (feed) | Aggregate frames/s (feed+drain) | Errors/EOFs/closes |
|---:|---:|---|---:|---:|---:|---:|---:|---:|
| 4,096 | 100 | exact | 31.37 ms | 194.56 ms | 100.0 | 13,056,454 | 1,812,924 | 0 / 0 / none |

The 4,096 × 1,024 combination is intentionally not admitted: one receiver per
stream would exceed the global 16,384 budget and the 512 Mi pod budget. Capacity
for higher aggregate stream counts remains a #18 soak item.

## 2026-12-15 follow-up (#18a): local source and read-deadline fix

The local-source and driver limitations above are fixed. `ws_soak --mode local` now seeds a valid
depth snapshot and emits every subscribed public stream type (`bookTicker`, `trade`,
`depth@100ms`, `kline_1s`); `--payload` adds single-kind, `depth-snapshot` (large RESET snapshots
with `--snapshot-levels`) and `combined` (`/stream?streams=...`) modes. The producer runs until
shutdown instead of ending mid-soak, client loops use a periodic read wake-up plus stop signal,
and the `slow` phase pauses only its injected fraction, records close `1013`, and reconnects the
closed clients for a resync snapshot. The five-phase local soak completes with `source_losses=0`,
`decode_errors=0`, zero client errors/gaps, and all four stream kinds delivered. B7/B8 results
(4,096 × 4 200-level depth/combined and 32 × 4 slow-consumer isolation) are recorded in
[`PERFORMANCE.md`](./PERFORMANCE.md#local-soak-and-18b-large-frameslow-consumer-follow-ups-18a-2026-12-15).
