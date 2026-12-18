# Options ledger 100k/1M-position acceptance (#57)

Date: 2026-12-18

This is the close-out acceptance table for the #57 options-ledger performance/scale work.
Implementation slices #57a–#57g landed earlier (History): contract-scoped position pages, incremental
open-interest counters, follower-preferred postcard reads, catalog symbol lookup, batched workers,
copy-on-write snapshots/indexed history pages and O(1) LiveContract lookup. This pass reruns the
published matrix at 100k and 1M positions across 128 contracts and records the live BFF cold-cache
and worker-roll checks.

## Environment and method

- **Host:** Apple M4 (10 cores, 25 GiB RAM), macOS 27.2.1, `rustc`/`cargo` 1.93.1, release bench
  profile (`cargo bench`).
- **Ledger fixture:** `options_ledger/benches/positions.rs`, 128 contracts (one underlying), 50%
  long / 50% short open positions distributed across all contracts, one account per short position
  plus 4,000 pre-funded placement users. 100k fixture: 100,000 positions, 54,001 accounts. 1M
  fixture: 1,000,000 positions, 504,001 accounts. Risk page limit 128.
- **Apply path:** 4,000 sequential `PlaceOptionIntent` buys against the pre-funded users, plus
  2,000 more while four reader tasks continuously contend on the state lock.
- **Reads:** 10,000 samples per read kind (`positions_by_contract(…,128)`, `contract_risk`,
  `contract_risks` for all 128 contracts, `position_view`, `user_state_view`).
- **Risk sweep:** walks every contract with `positions_by_contract` pages and performs one
  `account_risk` state-lock read for each short position (the per-short health check the worker
  performs, measured in-process rather than over gRPC).
- **Snapshot:** writes the canonical fixture snapshot, reopens it through
  `OptionStateMachine::open` (read + CRC + decode + validate), then builds a state-machine snapshot
  (`Arc` clone under lock, encode/write off-lock) and overlaps one apply to trigger the COW copy.
- **Live BFF and worker checks:** OrbStack `match-quickstart`, 146-contract options chain, three
  order-BFF replicas and one worker-supervisor replica. Cold cache means a freshly replaced pod's
  first request; warm means subsequent requests on the same pod. Worker-roll recovery is a
  `kubectl rollout restart deployment/quick-options-ledger-worker-supervisor` measured to new pod
  Ready, 5/5 children, and rollout completion while polling `/api/v1/backends`.

Reproduce the ledger benchmark:

```sh
cargo bench --manifest-path options_ledger/Cargo.toml \
  --features bench-support --bench positions
OPTIONS_BENCH_POSITIONS=100000 cargo bench \
  --manifest-path options_ledger/Cargo.toml \
  --features bench-support --bench positions
```

## Ledger scale matrix (128 contracts)

| Acceptance check | 100k positions | 1M positions |
|---|---:|---:|
| Snapshot encode + write (fixture) | 26.6 ms · 6.48 MB (6.2 MiB) | 206.9 ms · 64.09 MB (61.1 MiB) |
| Restore / rebuild / validate from snapshot | 40.7 ms | 829.2 ms |
| State-machine snapshot total | 22.8 ms | 213.4 ms |
| Snapshot clone / encode / write | <1 µs · 11 ms · 9 ms | <1 µs · 175 ms · 34 ms |
| Overlapping apply COW copy / apply total | 2.59 ms / 2.61 ms | 151.6 ms / 151.6 ms |
| Leader apply `PlaceOptionIntent` p50 / p99 (uncontended) | 1.5 µs / 3.8 µs | 1.5 µs / 3.9 µs |
| Leader apply p50 / p99 (4-reader contention) | 11.3 µs / 42.2 µs | 12.3 µs / 35.7 µs |
| Apply state-lock wait p50 / p99 / max (4-reader contention) | 8 / 32 / 86 µs | 9 / 28 / 101 µs |
| `positions_by_contract(128)` read p50 / p99 | 2.29 µs / 5.75 µs | 2.75 µs / 9.92 µs |
| `contract_risk` read p50 / p99 | 83 ns / 125 ns | 83 ns / 125 ns |
| `contract_risks` (all 128 contracts) p50 / p99 | 4.63 µs / 5.79 µs | 4.58 µs / 5.75 µs |
| `position_view` read p50 / p99 | 125 ns / 208 ns | 125 ns / 208 ns |
| `user_state_view` read p50 / p99 | 292 ns / 541 ns | 333 ns / 584 ns |
| Risk sweep, all 128 contracts | 25.7 ms total · 201 µs/contract avg | 313.9 ms total · 2.45 ms/contract avg |
| Risk sweep coverage | 100,000 scanned · 50,000 short health reads · 896 pages | 1,000,000 scanned · 500,000 short health reads · 7,936 pages |

Notes:

- The snapshot clone metric rounds to `0 µs` for a sub-microsecond `Arc` clone; the architecture
  is O(1) by construction (one `Arc` clone under the lock, encode/write off-lock).
- The overlapping-write COW copy at 1M positions is a full `OptionState` clone inside
  `Arc::make_mut` under the apply lock; it ranged 88–152 ms across runs, so it is the one
  snapshot-related cost that remains linear in state size. Normal snapshots without a concurrent
  write take the O(1) clone path above.
- The 100k historical `cargo test` measurement (130 ms encode in the debug test) was not comparable
  to the release bench above; both scales are now measured by the same release bench.

## Live BFF cold-cache and worker-roll checks (146-contract quickstart)

| Check | Result |
|---|---:|
| BFF cold `/api/v1/backends` (fresh pod, 183,718-byte response) | 49.7 ms first request; 3.9–5.9 ms warm |
| BFF cold `/eapi/v1/exchangeInfo` (fresh pod, 155,510 bytes) | 9.0 ms first request; 5.6–6.9 ms warm |
| BFF cold `/options/v1/contract?symbol=QQQ-261218-660-C` (fresh pod) | 3.6 ms first request; 2.3–2.9 ms warm |
| Worker-roll recovery: rollout restart → new supervisor pod Ready | 6.36 s |
| Worker-roll recovery: → all 5 children running | 6.51 s (`dispatcher`, `ingestor`, `bridge`, `expiry-0-4a0dc208`, `risk-0`) |
| Worker-roll recovery: `kubectl rollout status` complete | 6.72 s |
| BFF availability during worker roll (150 ms probe loop) | 43/43 requests OK; p99 14.1 ms |

The bridge child retried once on startup (one 1 s supervisor backoff, then running) while the other
four children stayed up; the rollout still reached 5/5 children in 6.5 s. The live cell remained
serving `/api/v1/backends` with zero probe failures during the roll.

## Result

All #57 acceptance checks pass at 100k and 1M positions across 128 contracts, with the BFF
cold-cache and worker-roll checks passing on the 146-contract quickstart cell. The options-ledger
implementation and acceptance evidence are complete.
