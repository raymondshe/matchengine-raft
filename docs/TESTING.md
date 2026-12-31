# Testing

> Engine commands below run from `match_engine/` or with
> `--manifest-path match_engine/Cargo.toml` from the repository root. The standalone projects have
> their own manifests (`order_system/`, `market_data_system/`, `k8s_control_plane/`).

## Test suite

`cargo test` builds one integration target (`tests/cluster`) plus unit tests in the library.

| Test | What it proves |
|---|---|
| `src/order_book/property_tests.rs` | Randomized differential tests against a reference model plus mixed GTC/IOC/FOK/GTD/Day/market/post-only/iceberg/stop orders and positive, zero and rebate fee rates under all fee-asset policies: visible book, fills, priority, no crossed book, volume conservation, sequence/last-trade state and deterministic replay |
| `src/order_book/conformance_tests.rs` | Explicit market-FOK, no-liquidity market, hidden-iceberg cancel/expiry, parked-stop GTD/Day expiry and fee-reporting cases for market, IOC and stop-child fills |
| `tests/cluster/test_cluster.rs` | 3-node gRPC cluster: init, learner, membership, write/read, linearizable read, leader forwarding, membership shrink; owns and shuts down every node |
| `tests/cluster/test_snapshot.rs` | Snapshot creation, log purge, a learner installing the purged state over the gRPC snapshot stream, and the periodic snapshot timer with the log-count policy disabled |
| `tests/cluster/test_storage.rs` | WAL framing, torn-tail truncation, segment rotation, byte-capped chunked appends with mid-batch rotation and failure rollback, staged snapshot validation/cleanup, a 20k-record multi-segment reopen, truncate/purge across segments, vote/committed persistence, snapshot build/install/reopen, corrupt-file rejection |
| `tests/cluster/test_restart.rs` | Full node restart recovering the order book, sequence, event window and idempotency map via WAL replay and via snapshot + newer WAL tail; also 2k-order large-log replay and a multi-chunk (~120 KB) snapshot boot |
| `tests/cluster/test_match_results.rs` | A node started with `--match-event-log` records rest/fill/cancel events in log order while the `/write` response stays unchanged; a second node checks stop triggers, GTD expiry and the new `/read` keys |
| `tests/cluster/test_market_data.rs` | A node started with `--market-data-log` publishes a reset snapshot, one trade message per taker, BBO, post-entry depth totals and a closed OHLC bar; the assertions check `market_seq` anchors and `/read marketdata_status` counters |
| `market_data_system` | Stream parsing and payloads, WebSocket snapshots/conflation/combined streams/control errors, multiple symbols on one connection with live `UNSUBSCRIBE`/`SUBSCRIBE`, an embedded-Aeron engine→two single-node subscribers→identical WebSocket frames under load test and fragmented-snapshot reassembly (`tests/aeron.rs`, feature `aeron`), plus real NATS/Aeron transport fan-out parity (`tests/transport_fanout.rs`, #18c) |
| `tests/cluster/test_events.rs` | `/write` returns events, `/events` pages by cursor, `client_order_id` retries do not duplicate an order, `--max-events` eviction is visible in `/events/status`, long-poll wakes on a racing write or returns an empty page at the deadline, gRPC `StreamEvents` streams a fill and an idle heartbeat, and the bridge sidecar publishes events and checkpoints its cursor |
| `tests/cluster/test_membership.rs` | Kill the elected leader: a surviving voter takes over with the committed book and accepts new writes. A learner added after the writes catches up through normal log replication, is promoted, and writes through its own node. An interrupted membership change converges to one of the two valid final voter sets, learner retries are idempotent, and a follower change is not applied locally |
| `tests/cluster/test_min_voters.rs` | The real no-fsync binary (with `RAFT_WAL_FSYNC_MS` unset) enforces the four-voter floor: shrinking to three voters is rejected while writes keep committing, and three live pods stay writable because the floor is on configured voters; the in-process library case covers `with_min_voters(4)` |
| `tests/cluster/test_leadership.rs` | Leadership transfers through the console action and `Raft::trigger()` under sustained write-batch load; unique sequences, one event per commit, original responses on key retries, identical final state |
| `tests/cluster/test_read_policy.rs` | Debug clock skew makes `local_lease` take the real `ReadIndex` fallback, with counter assertions and a read of the latest commit |
| `tests/cluster/test_concurrent.rs` | 800 keyed writes from four tasks across a leader kill: contiguous unique sequences, no duplicates, identical tapes and a timed-out key retrying to its original sequence |
| `tests/cluster/test_failure.rs` | Injected fsync failure at the commit marker produces no false ack, fail-stops the node, and keeps `/ready` 503 until recovery covers the durable tail after restart |
| `tests/cluster/test_snapshot.rs` | A follower's event cursor across a snapshot install either resumes at the boundary or reports an explicit eviction gap; a cancelled snapshot stream leaves no committed or staged snapshot and a retry installs a valid one |
| `tests/cluster/test_quorum.rs` | Five voters lose two then lose quorum and recover exactly; four no-fsync nodes stopped at different tails converge to one history with no lost ack; a four-process no-fsync grid SIGKILLed and restarted with an unsynced tail converges the same way |
| `tests/cluster/test_determinism.rs` | Same order stream across failover and snapshot/truncation yields identical event tapes, book and last trade; Day close crossing a transfer expires the same orders once everywhere |
| `tests/cluster/test_transport.rs` | Injected tonic `Unavailable`/`DeadlineExceeded`/`Unknown` on one follower's append stream map to Raft errors without panic; quorum survives and the target catches up after clearing |
| `tests/cluster/test_client.rs` | Exhausted leader discovery returns a typed error instead of hanging; a follower's auto-forward linearizable read observes the leader's commit without changing state |
| `tests/cluster/test_membership.rs` | Two learners joining before catch-up both install snapshots and are promoted one at a time to five voters with no joint config |
| `tests/cluster/test_async_wal.rs` | Delayed fsync worker drops an unflushed pending tail on reopen; `truncate_after`/`purge` flush pending appends before structural changes (`--features async-wal`) |
| `tests/cluster/test_late_join.rs` | A node with a stale snapshot/WAL is removed, misses 40 writes while the leader snapshots and purges, then rejoins as a learner and catches up from the live cluster; a second case keeps it in membership and proves a restarted voter with a lagging persisted WAL closes the gap and still commits as a quorum member |
| `tests/cluster/test_quorum.rs` | Quorum loss with three voters reduced to one: writes and batches are rejected, applied index and sequence stay frozen, then a restarted voter restores quorum with no divergent book or event tape |
| `tests/cluster/test_partition.rs` | A stopped and restarted former leader with a stale log cannot force a higher term or oust the healthy quorum; a running but transport-partitioned leader refuses writes, steps down to the majority on heal without a term bump, and converges on one committed history |
| `tests/cluster/test_log_reversion.rs` | End-to-end `allow_next_revert` watcher: a follower's WAL tail is truncated while it is stopped, the leader detects the reverted tail and grants one reset, and OpenRaft repairs it without a false reset for healthy peers |
| `tests/cluster/test_exactness.rs` | An 18-fractional-digit price and quantity round-trip through `/write`, `/read`, `/events`, the JSONL market-data feed, snapshot v11 and a restart without passing through `f64` |
| `tests/cluster/test_symbols.rs` | The HTTP edge rejects wrong-symbol `Place`/`Cancel`/`Amend` and whole batches with `400` before Raft, including sequence/book checks; a batch that configures a new symbol and places in one entry still works. Also covers precision rejection, the symbol lock and snapshot restart, plus `provision_symbol`/`wait_for_pretrade_ready` and `/pretrade/status` |
| `tests/cluster/test_health.rs` | `/health` reports the gRPC listener, leadership and WAL/state-machine state; `/ready` is `503` before initialization and `200` after a leader is elected; `/pretrade/status` reports symbolic readiness reasons |
| `tests/cluster/test_fee_assets.rs` | QQQ/USD ETF/fiat and BTC/USDT crypto/stablecoin metadata, tick/lot enforcement, quote-volume limit normalization, and quote-asset plus received-asset fee deduction |
| `tests/cluster/test_request_limits.rs` | Oversized JSON bodies, malformed input, invalid/oversized `client_order_id`s, oversized read keys and out-of-range event pages are rejected with `400`/`413` before Raft changes the book |
| `tests/cluster/test_fees.rs` | Maker and taker fee rates produce exact fill fees in `/write`, `/events`, the file sink and the market-data feed, and survive snapshot restart |
| `tests/cluster/test_console.rs` | Three-node cluster: embedded console assets, node/cluster APIs, unsafe-action rejection and leadership transfer through `/console/api/actions/transfer-leader` |
| `tests/cluster/test_batch_write.rs` | Multiple requests are applied in one Raft entry with per-item sequences, continuous event ordinals, and edge validation for empty, nested, oversized and duplicate-id batches |
| `tests/cluster/test_feature_matrix.rs` | Sends one order of every advertised type through `/write` and asserts the returned event kinds; follows rest → amend → partial fill → cancel and expiry/stop lifecycles, proving accepted actions emit explicit events rather than rejections; checks malformed bodies and unknown read keys |
| `tests/cluster/test_client.rs` | Typed no-leader and HTTP edge errors, retry/backoff after a dropped connection, and forwarding to the new leader after failover |
| `tests/cluster/test_failure.rs` | Fail-stop when the Raft core stops, injected WAL `ENOSPC`/`EIO`, SIGKILL during a write stream and SIGKILL during a learner snapshot install; the SIGKILL cases spawn the real binary |
| `match_engine/tests/replay/*/run.sh` | Shell-driven replay matrix for GTC, IOC, FOK, GTD, Day, market, post-only, iceberg, stop-market, stop-limit, amend, cancel, maker/taker fee, quote-fee and fee-overflow scenarios; each case compares the generated event sequence against its checked-in `expected-events.jsonl` |
| `match_engine/fuzz/` | `cargo-fuzz` targets for `OrderBook::execute_order`, WAL byte decoding, snapshot byte/content decoding and market-data wire decoding; the nightly scheduled workflow builds all four and runs a smoke pass |

The replay cases are not part of `cargo test`; run the whole matrix with
`./match_engine/tests/replay/run-all.sh`, or one case with `./match_engine/tests/replay/<case>/run.sh`. They use HTTP ports
`24211-24226` (gRPC `25211-25226`), one per case, and compare the generated match-event JSONL with
the checked-in reference. See `match_engine/tests/replay/README.md` for the case matrix and regeneration steps.

The fuzz targets are a separate nightly-only crate; see `match_engine/fuzz/README.md` and
`.github/workflows/fuzz.yml`.

Every integration test uses a unique temporary data directory and a unique checked-in base port.
The cluster test uses `21001-21003` (gRPC `+1000`), snapshot `21101-21103`, restart `21201-21207`,
match results/market data/events `21301-21307`, membership `21401-21403` and `21501-21502`,
late join `21601-21603`, exactness `21701`, symbols `21801-21803`, and the remaining suites
`21901-21937`. Ports are centralized in `tests/cluster/common.rs`; set
`MATCHENGINE_TEST_PORT_OFFSET=N` to shift every HTTP and derived gRPC port by `N` so a second
`cargo test` process can run concurrently. Stop leftover processes (`pkill -f matchengine-raft`)
before rerunning.

`test_cluster.rs` and every other integration suite use the same helper, so the offset applies to
in-process nodes, spawned binaries, proxies and membership addresses consistently.

## Replaying orders

`replay_orders` starts an in-process node with `--match-event-log`, replays an orders JSONL file in
`/write_batch` batches, then compares the generated match events with a reference file:

```shell
cargo run --release --example replay_orders --   --orders orders.jsonl   --expected expected-events.jsonl
```

Each orders line is either a `MatchEngineRequest` or a bare `Order` (wrapped as `Place`); blank
lines and `#` comments are ignored. `Batch` lines are submitted as one entry, and individual
requests are grouped by `--batch-size` (default 128). The comparison ignores `node_id` and
`event_id.log_index` by default; pass `--strict-log-index` for an exact event id. Use `--actual` to
keep the generated JSONL, `--keep` to keep the temporary node data, and `--help` for the rest.

`replay_orders_events` is the API-source companion: it leaves the node-local event sink off,
replays the same input, then pages the replicated `POST /events` log and compares that. It verifies
what feed consumers actually read, including retention and event ids:

```shell
cargo run --release --example replay_orders_events -- \
  --orders orders.jsonl \
  --expected expected-events.jsonl \
  --events-limit 100
```

Run the whole replay matrix through the API source with `./match_engine/tests/replay/run-all.sh events`.

Checked-in cases live under `match_engine/tests/replay/`: one directory per order type or lifecycle
operation, each with `orders.jsonl`, `expected-events.jsonl`, `run.sh` and a scenario README. The
matrix covers GTC, IOC, FOK, GTD, Day, market, post-only, iceberg, stop-market, stop-limit, amend,
cancel, maker/taker fee deduction, quote-asset fees and fee overflow. Run everything with
`./match_engine/tests/replay/run-all.sh`, or one case with `./match_engine/tests/replay/<case>/run.sh`.

## Public REST functional suite (Rust)

Track A of TODO #68 — Public REST functional assurance ([detailed plan](./API_FUNCTIONAL_TEST_PLAN.md)) is a standalone,
dependency-light Rust crate under [`tests/api/`](../tests/api/README.md). It drives the public
product REST API (`/api/v1`, `/api/v3`, `/fapi/v1`, `/delivery/v1`, `/options/v1`, `/eapi/v1`)
against the quickstart/OrbStack lab without asserting on internal/legacy routes, ledger gRPC or
engine routes. It follows the replay layout: one directory per case with `case.rs`, executable
`run.sh` and `README.md`, discovered by `build.rs`, plus a top-level `run-all.sh`.

```shell
./tests/api/run-all.sh                 # all implemented cases
./tests/api/run-all.sh foundation      # suite filter
./tests/api/run-all.sh contract        # source route attributes vs manifests/routes.json
./tests/api/cases/foundation/API-CON-01/run.sh
cargo test --manifest-path tests/api/Cargo.toml --locked
```

By default the suite targets the OrbStack lab front door `http://127.0.0.1:8080` and the
pre-provisioned account `fixed_user: 1000`. Set `API_TEST_UNIQUE_USERS=1` to allocate/seed a unique
high user block per case through `kubectl exec … ledger-cli seed` on `quick-spot-ledger-1-0`
(`API_TEST_SEED_MODE=auto|kubectl|skip`, `API_TEST_REQUIRE_SEED=1` to require seeding);
`API_TEST_BASE_URL` points at another lab origin and `API_TEST_USER_ID` overrides the fixed user.
`manifests/profiles.json` pins the fixture symbols, precision, fees, user slots and known-gap
flags; `manifests/routes.json`
maps all 143 public source routes to case IDs or an explicit exclusion and pins the order-type
allowlists and known gaps. Assertions use exact decimal strings (`rust_decimal`) and an
independent oracle; no binary float is used for prices, quantities, fees, margin or PnL.

All Track A phases are implemented: 46 cases cover foundation/contracts (`API-CON-01`–`API-CON-07`),
public-REST smoke (`API-SMOKE-01`), spot (`API-SPT-01`–`API-SPT-11`), perpetual
(`API-PER-01`–`API-PER-08`), delivery (`API-DLV-01`–`API-DLV-07`), options
(`API-OPT-01`–`API-OPT-08`) and cross-product hardening (`API-X-01`–`API-X-04`). The route
manifest maps all 143 public source routes: 125 implemented, 12 planned, 6 explicit exclusions,
0 unowned.

```
./tests/api/run-all.sh                 # full live OrbStack matrix
./tests/api/run-all.sh spot            # one suite (foundation|smoke|spot|perp|delivery|options|cross_product)
./tests/api/run-all.sh contract        # route manifest/source parity check (125/6/0)
```

Fixture-only setup/cleanup uses `kubectl exec` ledger CLIs (`ledger-cli`, `perp-cli`,
`delivery-cli`, `delivery-expiry`, `options-cli`) and `kubectl delete pod` on one of the two
`quick-orders` replicas in `API-X-02`; assertions are public REST only. Known contract and fixture
gaps (extractor errors, route/auth/profile quirks, funding/expiry/stale-mark/worker-restart
fixtures) are pinned explicitly in tests and `tests/api/manifests/routes.json` rather than skipped.
The CI `api-tests` job runs formatting, clippy, unit tests and the route contract check; the live
matrix runs against the OrbStack lab (`./tests/api/run-all.sh` + JSON/JUnit reports) on release.

## Semantic and recovery assurance (Track B, #68b)

Track B complements the public REST suite with internal semantic and recovery evidence, mapped
case-by-case in [`API_FUNCTIONAL_TEST_PLAN.md`](./API_FUNCTIONAL_TEST_PLAN.md) §10:

- engine golden replay (`match_engine/tests/replay/`), reference-model property/differential tests
  (`match_engine/src/order_book/property_tests.rs`) and the 20-case RAFT fault matrix
  (`match_engine/tests/cluster/test_*`, `docs/RAFT_EDGE_CASE_TEST_MATRIX.md`);
- randomized ledger conservation/invariant tests for spot, perp, options and delivery
  (`ledger/src/state.rs`, `perp_ledger/src/state/tests.rs`, `options_ledger/src/state.rs`,
  `delivery_ledger/src/state/tests.rs`);
- replicated outbox-claim/lease idempotency and snapshot/restart coverage across the ledgers,
  including `delivery_ledger/tests/semantic_recovery.rs`;
- settlement-source fault tests for options (`options_ledger/tests/workers.rs`) and delivery
  (`delivery_ledger/tests/semantic_recovery.rs`): HTTP/source failures, malformed or stale
  quotes, outlier quorum filtering, unhealthy windows, fail-closed behavior, static fallback only
  when the mark source is unusable, and idempotent adoption of a replicated settlement.

Run the fast matrix with `cargo test` per crate (or `--locked` where CI uses it); the engine
goldens run through `./match_engine/tests/replay/run-all.sh` and the isolated RAFT evidence through
`python3 scripts/raft-edge-acceptance.py`. These tests prove internal bounds and recovery
behavior; they do not replace the public REST suite or certify production consensus safety.

## Consensus edge-case roadmap

The table above is the inventory of what exists. The design and acceptance
evidence for the multi-node Raft cases — quorum loss, partition/heal, automatic
log-reversion recovery, interrupted membership changes, stale-lease fallback,
snapshot cancellation and cross-node event determinism — is in
[`docs/RAFT_EDGE_CASE_TEST_MATRIX.md`](./RAFT_EDGE_CASE_TEST_MATRIX.md). It
includes priority, fault-injection hooks, invariants and the proposed port
ranges. The late-join cases it builds on are in
`tests/cluster/test_late_join.rs`. Run the isolated, `--test-threads=4`,
ten-repeat P1 recovery and async-WAL acceptance evidence with
`python3 scripts/raft-edge-acceptance.py`; the latest recorded evidence and
fidelity decisions are in §9 of that matrix.
