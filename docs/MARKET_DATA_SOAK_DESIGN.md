# Market-data fan-out and slow-consumer soak — design

- **Date:** 2026-11-25
- **Status:** the prior soak design is implemented and validated on OrbStack; see `TODO.md`
  History (2026-11-26). The #18b core aggregate-cap/frame-byte evidence is recorded in
  `PERFORMANCE.md` (2026-12-09); the #18a local-soak source/read-deadline fix and the B7
  large-frame aggregate and B8 slow-consumer `1013` follow-ups landed 2026-12-15 (see
  `PERFORMANCE.md#local-soak-and-18b-large-frameslow-consumer-follow-ups-18a-2026-12-15`). Real
  NATS/Aeron ingestion fan-out parity (`#18c`) landed 2026-12-22 and is recorded in
  `PERFORMANCE.md#real-natsaeron-ingestion-fan-out-parity-18c-2026-12-22`. The B9
  progressive RSS/FD curve remains optional capacity profiling. This design document is retained as
  the evidence and reproduction guide.
- **Scope:** `market_data_system` WebSocket fan-out, the engine market-data tap, and the OrbStack
  deployment. Does **not** change matching semantics or prove multi-host Aeron/NATS behaviour.

## 1. Goal

Prove that the market-data tier stays bounded and that a hostile or slow WebSocket population cannot
affect the matching engine. The three questions the soak must answer:

1. **Bounded fan-out:** with many symbols, 1,024-stream connections, control churn, snapshot-request
   storms, slow consumers and reconnect bursts, do queue depth, memory, broadcast lag and close
   rates stay within the configured caps?
2. **Graceful degradation:** when a consumer falls behind, does the service isolate it (`1013`,
   `GAP`/resync, snapshot refresh) without head-of-line blocking other consumers?
3. **Engine isolation:** does `apply`, Raft commit/apply rate and write latency remain unchanged
   compared with an identical load that has no WebSocket clients?

The result belongs in [`docs/PERFORMANCE.md`](./PERFORMANCE.md) next to the existing
`ws_fanout` table, and a short run-report should be attached as JSONL.

## 2. Current design (evidence)

```text
engine apply ──► depth journal + MatchEvents ──► MarketDataTap::publish (try_send, bounded)
                                                  │  off-thread MarketDataProcessor
                                                  ▼
                                        NATS / Aeron / JSONL source
                                                  │
                                                  ▼
                              per-symbol Feed (shadow book, bars, reset snapshots)
                                                  │  Registry::publish → broadcast::Sender<Bytes>
                                                  ▼
                        one forward task per (connection, stream) subscription
                                                  │  coalesce latest-value streams, conflate, budget
                                                  ▼
                              per-connection mpsc::Sender<Outbound> → WS writer
```

### 2.1 Local cache is the serving path (design target — already implemented)

Confirmed target: **the market-data service answers clients from its own per-symbol cache and must
not issue per-client or periodic HTTP queries to the engine.** A newly connected client may trigger
one asynchronous snapshot *request*, but it never waits for the engine before the WebSocket is
usable. Evidence in the current code:

- `feed::SharedState` holds the shadow depth, BBO, bar history, `last_update_id`, `snapshot_seen`,
  `depth_stale`, heartbeat deadline, epoch and leader id for every symbol. `session::subscribe`
  attaches to the broadcast **first**, then builds the response from
  `snapshot_payload(&runtime.shared, ...)`; `/ready` and `/metrics` also read this cache. There is no
  engine HTTP client in `market_data_system` — the only `reqwest::Client` is the TDengine history
  writer.
- When a depth/BBO subscriber joins with an empty or stale cache, `subscribe` fires **one**
  `requester.request(depth)` on stream 2010 and immediately pushes whatever the cache holds; it does
  not block the session. The client sees live frames as they arrive and a reset snapshot when it
  lands.
- `Feed::run` requests a snapshot once at startup and retries every 5 s **only while**
  `snapshot_seen` is false. The engine also publishes a periodic reset snapshot (default 30 s) and a
  fresh one on leadership gain, so a healthy feed is refreshed without being polled.
- Consequently `snapshot_requests` should be **O(1) per symbol per cold/stale episode**, never
  proportional to the number of connected clients. The soak must verify that plateau. The snapshot
  request channel is unbounded for NATS and `try_send`-bounded for Aeron; if P4 shows joins while
  stale can enqueue an unbounded burst, the fix is a per-symbol debounce, not more engine polling.

Facts that constrain the soak:

- The engine tap is a bounded `tokio::sync::mpsc` (`queue_capacity = 8,192` by default) and
  `MarketDataTap::publish` uses `try_send`; a full queue sets a gap marker and increments
  `dropped_frames`. Publishing happens **after** the state-machine lock is released
  (`StateMachineStore::publish_pending`), so WebSocket backpressure never enters `apply`.
- `market_data_system::feed::Registry` holds one lazy `broadcast::Sender<Bytes>` per stream key;
  payloads are encoded once per publication and shared as `Bytes` with all receivers. Broadcast lag
  is a signal, not a queue that grows without bound.
- Each subscription owns a forward task and a per-connection `mpsc` queue. `latest_value` streams
  (`bookTicker`, partial depth) drain newer broadcast values with `try_recv`; terminal connections
  conflate at 100 ms and enforce a 2,000 frame/s budget by default (`fast` connections stay exact).
  A full per-connection queue increments `slow_closes` and closes that consumer with `1013`.
- The stream catalogue and cheapest caps are enforced in `session.rs`: terminal `max_streams`,
  fast `fast_max_streams`, global `max_connections`, a 5 control-message/s limiter per connection,
  subscription limits checked before any mutation, and a 24 h connection lifetime.
- A depth subscriber joining with an empty/stale shadow cache calls `request_snapshot`; the feed also
  retries a snapshot every 5 s until `snapshot_seen`. `snapshot_requests`, `resyncs`, `gaps` and
  `slow_closes` are already exported through `/metrics` and the JSON→Prometheus bridge.
- Current lab deployment (`global-marketdata`, rendered from the CRD): 8 symbols,
  `--max-connections 4096`, `--max-streams 1024`, `--queue 1024`, `--fast-max-streams 32`,
  `--terminal-conflation-ms 100`, HPA min 1 / max 2, NATS transport, history enabled.
- Existing baseline: `docs/PERFORMANCE.md` §“WebSocket fan-out” records 110–186k aggregate frames/s
  on loopback with 16–64 clients on one `bookTicker` stream. That is a microbenchmark: no Aeron/NATS
  ingestion, no multi-symbol catalogue, no control churn, no engine under load, no slow clients.

## 3. Workload model

The soak uses the deployed global terminal service (8 symbols) as the primary target and one
fast-only shard service as the control. All load originates inside the lab via the ingress hosts; no
Internet client is used.

| Phase | Connections | Streams/client | Symbols | Control churn | Intent |
|---|---:|---:|---|---|---|
| P0 baseline | 0 | 0 | 8 | none | Record engine and service metrics with the continuous replay running but no WS clients. |
| P1 warm | 16 | 8 mixed | 8 | none | Verify steady state and collect per-stream fan-out/queue baselines. |
| P2 scale | 64, 128 | 32 mixed | 8 | 0.5 SUBSCRIBE/UNSUBSCRIBE per client/s | Reach realistic terminal concurrency; exercise registry add/remove and rate limiter. |
| P3 maximum | 256 | 1,024 terminal / 32 fast | 8 | 1 control msg/s/client | Approach the configured caps; bounded-time stress, abort on stop conditions. |
| P4 snapshot storm | 128 | depth + bookTicker | 8 | burst joins with stale cache | Drive `snapshot_requests`; verify the async request stays episode-scoped (not per client), queue bounds hold and engine request load is bounded. |
| P5 slow consumers | 128 | mixed | 8 | 25% stop reading for 10 s | Verify `1013`, `GAP`, resync recovery and isolation of healthy clients. |
| P6 reconnect burst | 256 | mixed | 8 | restart 50% simultaneously | Measure resync time, snapshot requests, HPA reaction and stream-key cleanup. |
| P7 cooldown | 0 | 0 | 8 | disconnect all | Verify queues drain, registry keys return to baseline, HPA returns to min, no restarts. |

Stream mix per terminal connection: `bookTicker`, `depth@100ms`, `depth5@100ms`, `trade`,
`kline_1s`, `status` for each assigned symbol, repeated until the target stream count is reached.
At least 20% of streams should be sequenced (`depth*`, `trade`, `kline`) so conflation cannot hide
queue growth. P3 is deliberately short (5 minutes) because 256 × 1,024 is 262k receivers, the
amplification case called out in the security review.

Offered market-data rate is the existing continuous replay harness (`scripts/replay-continuous.sh`)
plus the normal lab tape; do not synthesise order flow directly into the engine. A local-only
variant of P1–P3 uses `channel_source` for deterministic frame rates and is run first, before the
deployed soak.

## 4. Harness design

### 4.1 Code

Add `market_data_system/benches/ws_soak.rs` (or a `soak` subcommand in `ws_fanout.rs`) with two
modes:

- **local** — start the service in-process with a `channel_source`, like `ws_fanout`, for
  deterministic offered rate and direct access to internal stats. Used in CI-friendly smoke runs.
- **remote** — connect to `WS_BASE_URL` (terminal ingress `/md/ws` or a fast-service `/ws`) and read
  metrics from `METRICS_URL` (the JSON `/metrics` of the target service through the bridge or a
  port-forward). Used for the OrbStack soak.

CLI:

```text
--mode local|remote
--clients N --streams-per-client N --symbols a,b,c
--duration SECONDS --rate FRAMES_PER_SECOND   # local only
--churn-per-sec FLOAT --slow-fraction FLOAT --reconnect-burst PCT
--snapshot-storm BOOL --label NAME --out PATH.jsonl
```

Each client task records: frames received by stream kind, sequence gaps detected (for depth),
`1013`/policy/pong close codes, reconnect count, and client-side p50/p99 frame latency. The driver
samples service and engine metrics every second and writes one JSON object per sample with a run
label and phase tag.

### 4.2 Deployment wrapper

Add `scripts/market-data-soak.sh` to:

1. assert the lab is healthy (`kubectl get pods`, manager health, `scripts/check-observability.sh`);
2. snapshot HPA/PDB state and current metrics for P0;
3. run the phases in order with stop conditions, collecting JSONL under `dist/soak/<label>/`;
4. query Prometheus through `kubectl -n match-observability exec deploy/prometheus -- wget ...`
   for the trend queries below, plus `/api/v1/query` for HPA scaling events from kube-state metrics
   if available (otherwise record replica counts directly);
5. generate a Markdown table into `docs/PERFORMANCE.md` or a standalone run report and exit non-zero
   on any hard failure.

### 4.3 Metrics to collect

Existing metrics are sufficient for a first pass; these additions are recommended before the final
run so the "slow consumer" and CPU claims are measurable rather than inferred:

| Metric | Source | Why |
|---|---|---|
| `marketdata_queue_depth` / `marketdata_queue_peak` | `feed::Stats`, sampled in each forward task from `out_tx.capacity()` | Prove per-connection queue stays ≤ `--queue`; detect head-of-line buildup. |
| `marketdata_encode_ms_total` / `marketdata_frames_encoded` | time `frame_bytes`/`wrap` in the forward task, aggregate atomically | Per-instance encode CPU attribution; distinguish JSON cost from broadcast cost. |
| `marketdata_close_code_total{code}` | `session.rs` close path | Replaces the single `slow_closes` counter with labelled `1013`, policy, pong, lifetime, client-close reasons. |
| `marketdata_broadcast_lag_total` | `RecvError::Lagged` in `forward` | Quantify broadcast overrun before it becomes a client-visible `GAP`. |
| `marketdata_subscribers{stream,symbol}` | `Registry` counts | Prove stream keys are released after mass disconnect. |
| engine tap counters | `/console/api/node` → `market_data` or `/read marketdata_status` | `queued_peak`, `queue_capacity`, `dropped_frames`, `gaps`, `frames` must not move under WS load. |
| engine apply/Raft | `/metrics` via bridge | `matchengine_last_applied`, `matchengine_last_log_index`, `matchengine_term`, transport stream counts, `runtime_stats` when profiling is enabled. |
| client write latency | replay harness or `e2e --duration --clients` | p50/p99 with and without WS load, same offered write rate. |
| pod resource use | `kubectl top pod`, cgroup CPU, RSS, Prometheus | HPA max, OOMKill, restart count, memory growth. |

Prometheus queries used by the wrapper (examples; bridge flattens JSON to these prefixes):

```promql
rate(marketdata_published[1m])
rate(marketdata_gaps[1m]) + rate(marketdata_resyncs[1m])
rate(marketdata_slow_closes[1m])
rate(marketdata_snapshot_requests[1m])
max(marketdata_queue_peak) <= 1024
rate(matchengine_last_applied[1m])
histogram_quantile(0.99, sum(rate(e2e_write_latency_bucket[5m])) by (le))
```

The bridge caches for 5 s and Prometheus scrapes every 15 s, so these are trend signals. Per-second
decisions in the harness use the direct JSON `/metrics` endpoints.

## 5. Pass / fail criteria

**Hard failures (stop the soak immediately):**

- Any engine pod restarts, loses leadership unexpectedly, or stops advancing
  `last_applied`/`last_log_index` for more than 5 s under continued writes.
- Engine tap `dropped_frames`, `gaps` or `queued_peak` increase relative to P0 while WS load changes.
  Any increase means backpressure reached `apply`, which the design forbids.
- Market-data pod OOMKill, restart, `CrashLoopBackOff`, or HPA pinned at max with `/ready` false.
- `marketdata_queue_depth` exceeds the configured `--queue` cap, or healthy clients receive
  `GAP`/`1013` outside the injected slow-consumer phase.
- Snapshot request rate grows without bound after a storm (no plateau within 30 s).

**Success criteria:**

- Engine write p50/p99 and commit/apply rate within **±10%** of P0 under the same offered write load;
  no change in Raft transport stream counts beyond normal election/heartbeat variance.
- Bounded fan-out: queue peak ≤ cap, per-stream broadcast lag returns to zero after each burst, and
  RSS at the end of P6 is within 20% of the P1 steady-state value at the same connection count.
- Slow consumers are isolated: injected clients are closed with `1013` and receive a resync/snapshot
  on reconnect; healthy clients on the same pod keep contiguous depth sequences and no `GAP`.
- Snapshot storms are absorbed: `snapshot_requests` plateaus at a small value per symbol (not one
  per joining client, not a rising 5 s retry after `snapshot_seen`), engine snapshot traffic shows no
  sustained spike, and `/ready` remains true for all 8 symbols. Client response time is measured from
  the local cache path, not from an engine round trip.
- Mass reconnect recovers within 30 s: subscriber/stream counts return to pre-burst levels, no
  leaked stream keys in `Registry`, HPA returns to min during P7.
- All results recorded in a JSONL run report with the exact image tags, HPA settings and lab state.

Thresholds are deliberately relative to a same-host baseline rather than absolute frame rates: the
existing 110–186k frames/s table already covers local peak throughput, and third-party comparisons
must not be claimed without a pinned host.

## 5.1 #18b follow-up actions — aggregate tier and large-frame byte budget

**Scope and current fact.** `4,096` connections and `1,024` streams per connection are independent
protocol maxima. The process-wide `max_subscriptions` default is **16,384**, so the literal
`4,096 × 1,024 = 4,194,304` receiver product is intentionally rejected. #18b is therefore a
capacity-boundary proof, not a promise to serve four million subscriptions: record where admission
stops, how the rejection behaves, and what a large or combined frame costs in queue bytes.

### 5.1.1 Define the admissible shapes

1. Record the current limits in one table: `max_connections=4,096`, `max_streams=1,024`,
   `fast_max_streams=32`, `max_subscriptions=16,384`, `queue=1,024`,
   `max_queue_bytes=1 MiB`, `max_total_queue_bytes=256 MiB`, `broadcast_capacity=1,024`.
2. Treat **4,096 connections × 4 terminal streams** (16,384 subscriptions) as the aggregate tier.
   Treat **16 connections × 1,024 streams** as the per-connection stream ceiling. The
   `4,096 × 1,024` request is the rejection case. The production `snapshot_levels` default is
   **200**; the existing fan-out bench sets 20, so measure both.
3. Decide whether the process-wide cap should remain 16,384 or be derived from a published
   per-connection average. Do not raise it without a measured RSS and queue-byte result.
4. Expose the effective limits and rejection counters on `/metrics` and `/ready` (or document the
   existing fields if already exposed): connections, subscriptions, `subscription_rejections`,
   `slow_closes`, `queue_bytes`, `queue_bytes_peak`.

### 5.1.2 Make cap behavior deterministic and testable

5. Add fast cap tests with reduced limits in `market_data_system/tests/ws.rs` (or a new
   `tests/capacity.rs`) for the boundary behavior, and assert the same rules at the real limits in
   the opt-in harness:
   - `max_connections` admits the configured count and rejects the next connection cleanly;
   - `max_subscriptions` admits exactly the configured count and rejects the next subscription;
   - `max_streams` admits 1,024 on one connection and rejects 1,025;
   - a rejected subscription or connection does not increment accepted-subscriber/queue counters
     or leak a receiver;
   - the 4,096-connection and 16,384-subscription rows are bench/remote evidence, not CI unit tests.
6. Record the actual rejection surface: HTTP status for the 4,097th upgrade (or handshake close),
   WebSocket error frame/close code for a rejected stream, and the metric increments. Do not rely on
   a client timeout to discover the cap.
7. Verify that a rejected large subscription does not leave a subscriber count, broadcast receiver,
   or queue-byte reservation behind after the connection closes.

### 5.1.3 Extend the harness

8. Add a local `--aggregate` mode to `ws_fanout` (or a `ws_soak` phase) that:
   - accepts `--max-connections`, `--max-subscriptions`, `--max-streams`,
     `--max-queue-bytes`, `--max-total-queue-bytes` and `--snapshot-levels`;
   - supports `--connect-delay-ms`, `--connect-retries` and `--subscribe-chunk` for the
     4,096-connection setup burst;
   - supports `--streams-per-client`, a mixed stream set and a `--payload` selector for
     `bookTicker`, `trade`, `kline`, `depth-update`, `depth-snapshot` and
     `combined` (`/stream?streams=...` envelope);
   - asserts the expected admitted/rejected counts and exits non-zero on a mismatch.
9. Add a synthetic depth/large-frame source. The current local source emits only BBO; the
   remote soak can use the live feed. For a deterministic run, generate a valid depth snapshot at
   20 and 200 levels, depth deltas, and a combined envelope with a repeated stream wrapper.
10. Sample and write JSONL per second: effective limits, connection count, subscription accepts and
    rejects, `queue_bytes`, `queue_bytes_peak`, `slow_closes`, `broadcast_lag`, close codes, RSS and
    FDs. Include the run label and exact image/config.

### 5.1.4 Measure the byte budget

11. Measure exact UTF-8 JSON frame sizes at the configured `snapshot_levels`:
    BBO, trade, 1s/1m kline, depth update, 20-level depth snapshot, 200-level depth snapshot and a
    combined envelope. Record p50/p99/max bytes per frame and the encoded/queued byte count.
12. Compute worst cases before the run:
    - per connection: `queue × max_frame_bytes` versus `max_queue_bytes` (1 MiB);
    - process: `max_connections × average_frame_bytes` and the 256 MiB
      `max_total_queue_bytes` ceiling.
    State which limit binds first for BBO, depth and combined traffic.
13. Run a slow-consumer phase with a depth snapshot client that stops reading. Confirm the
    per-connection byte cap closes it with `1013`, the global cap does not starve healthy clients,
    and a reconnect resyncs from the cached snapshot. Record queue-byte peak and close codes.
14. Run the large-frame shape at the aggregate tier (4,096 connections × 4 streams) and at
    `16 × 1,024`; record queue-byte peaks, RSS, FDs and any `1013` closes. Do not claim the
    4,096 × 1,024 product.
15. Run the final B2 and B7 evidence in **remote mode** with the driver in a separate process (or
    against the deployed service). The in-process `ws_fanout` shares the host CPUs between client
    and server and is a microbenchmark, not a capacity claim.
16. Record HPA state and CPU/memory during B2/B7; the current HPA is CPU-only, so queue pressure and
    idle non-readers do not trigger scale-out. State the configured max and whether it was reached.

### 5.1.5 Run matrix and evidence

| Run | Shape | Purpose |
|---|---|---|
| B1 | 4,096 × 1 BBO | Connection ceiling and baseline memory/FD cost |
| B2 | 4,096 × 4 mixed | Aggregate 16,384-subscription tier |
| B3 | 16 × 1,024 mixed | Per-connection stream ceiling |
| B4 | 4,096 × 1,024 attempt | Rejection shape and counter/close behavior |
| B5 | 1 × 1,025 request | Per-connection cap boundary |
| B6 | 1,024 streams on one connection | Stream-ceiling stability |
| B7 | 4,096 × 4 depth/combined | Large-frame byte budget at aggregate tier |
| B8 | slow depth consumer + healthy peers | `1013` isolation and resync |
| B9 | 1/64/256/1,024/4,096 progressive | RSS, FDs and queue-byte curve |

Each run records: image tag, config, start/end time, admitted connections, accepted/rejected
subscriptions, close codes, queue bytes/peak, broadcast lag, slow closes, RSS, FDs, and the engine
tap/apply counters from the isolation check. The final report belongs in
[`PERFORMANCE.md`](./PERFORMANCE.md) and a JSONL artifact under `dist/soak/`.

**Progress (2026-12-09):** B1 (4,096 × 1), B2 (4,096 × 4, 16,384 subscriptions) and B3
(16 × 1,024) passed with zero rejects/errors and queue peaks of 526,040 / 1,593,128 / 425,184 B;
the 200-level depth and combined frames measured 12,278 / 12,317 B. B4's literal 4,096 × 1,024
product remains rejected by the 16,384 subscription cap.

**Progress (2026-12-15, #18a):** local `ws_soak` now seeds a valid depth snapshot, emits all four
public stream kinds (`bookTicker`, `trade`, `depth@100ms`, `kline_1s`) plus `--payload
depth-snapshot|combined` large frames, uses a periodic read deadline, runs its producer until
shutdown, and counts/reconnects slow-consumer `1013` closes. The local five-phase soak completed
with zero client errors, sequence gaps, source losses, decode errors or identity/stream-mismatch
counters. B7 passed for both 4,096 × 4 raw `depth@100ms` and 4,096 × 4 combined `/stream` with
200-level frames (0 errors/gaps/`1013`, peak RSS 921–969 MiB; max frames 12,289/12,329 B). B8
passed with 32 × 4 depth clients, 25% paused for 1.5 s and a 64 KiB per-connection cap: the 8 slow
clients were the only ones closed with `1013`, all 8 reconnected and received a resync snapshot,
and healthy peers stayed contiguous. Results and commands are in
[`PERFORMANCE.md`](./PERFORMANCE.md#local-soak-and-18b-large-frameslow-consumer-follow-ups-18a-2026-12-15);
the B9 progressive RSS/FD curve remains optional profiling.

**Acceptance for #18b (core):** the aggregate-cap result and byte limits are recorded, the
4,096 × 1,024 product rejection is explicit, the 4,096 × 4 and 16 × 1,024 tiers pass their
queue/error bounds, and the large/combined-frame budget is stated as a formula plus measured
values. B7/B8 were closed by #18a on 2026-12-15; the B9 RSS/FD curve remains optional profiling.
No production claim is made for the rejected product.

## 6. Safety and stop conditions

- Run only in the lab namespace; use the existing ingress hosts and the current images. Never point
  the soak at a production overlay.
- Keep the HPA max at 2 during P0–P6; do not raise it to "make the test pass" without recording a new
  config. P3 is capped at 5 minutes.
- The harness reserves a separate admin WebSocket client that stays healthy; if it sees a `GAP` or
  `1013` outside an injected phase, it aborts the run.
- Before each phase, snapshot Pod/HPA state. On abort, disconnect all clients, wait for cooldown and
  re-run `scripts/check-observability.sh`; record any residue.
- Do not change matching, WAL or snapshot settings. The soak is observational except for the
  proposed metrics additions in §4.3.

## 7. Execution plan

1. Land the metric additions (§4.3) and a unit test for close-reason counting; rebuild the market-data
   image and roll the lab.
2. Implement `ws_soak.rs` and run the **local** variant in CI-like form (P1–P3, 60 s each) to catch
   driver bugs cheaply.
3. Run the deployed soak once with the continuous replay at its normal rate; publish the run report
   and a short section in `docs/PERFORMANCE.md`.
4. If P4/P5 fail, fix the root cause in the service (likely snapshot-request debouncing per symbol or
   earlier close of slow consumers) and repeat from that phase; do not hide it by raising caps.
5. If P0–P2 fail, stop and treat it as a real fan-out defect, not a tuning exercise; file a P1/P2
   item with the captured JSONL and re-prioritise.

## 8. Risks / open questions

- **Single host:** all pods share one OrbStack kernel and one NATS broker, so network and CPU
  contention are shared. Results prove per-instance boundedness, not multi-host fabric behaviour
  (which remains a P1 production gate).
- **Per-IP quotas are not implemented** (P1 public-edge item). The soak can quantify the risk of one
  client opening many connections, but must not claim the risk is mitigated.
- **Snapshot-request amplification:** the request is async and episode-scoped today, but a burst of
  depth joins while the cache is stale can still enqueue one request per join. P4 will quantify it;
  a per-symbol debounce is the proposed fix if the request count tracks client count.
- **Fast vs terminal conflation:** fast connections are exact, so they will expose queue pressure
  earlier than terminal connections. Keep both in the mix.
- **Metrics cardinality:** labelled close codes and per-stream subscriber gauges are bounded by the
  stream catalogue; do not add per-client labels.
- **History tier:** the per-symbol fast services write TDengine bars; the global service is read-only
  (`--history-read-only`) and serves `/klines` from the same store. P0 should include a note on
  `history_dropped_events`/`history_dropped_rows` from the writer pods to ensure fan-out load is not
  silently starving the historical writer, and verify no writer runs in the global pod.

## 9. Deliverables

- `market_data_system/benches/ws_soak.rs` with local/remote modes.
- `scripts/market-data-soak.sh` wrapper and stop-condition logic.
- Metric additions in `market_data_system/src/{feed.rs,session.rs}` if required.
- `docs/PERFORMANCE.md` section with the run table and a JSONL report under `dist/soak/` (gitignored).
- Updated TODO item #8 with the measured outcome and any follow-up item created from a failure.
