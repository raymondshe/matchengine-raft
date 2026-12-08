# Ledger crash/eviction recovery matrix (#45e)

This matrix is the acceptance evidence for the ledger's fail-closed recovery paths. Each row names
the test that exercises the real seam and the invariants it asserts. Run the ledger tests from
`ledger/`:

```sh
cargo test --test dispatch_e2e
cargo test --test ingest_e2e
cargo test --test resync_e2e
cargo test --test single_node
cargo test --lib store::state_machine
```

## Matrix

| Case | Test | What is exercised | Invariants |
|---|---|---|---|
| Engine submission eviction | `dispatch_e2e::committed_place_intent_is_dispatched_and_bound_once` (quarantine section) | A Pending outbox record that an earlier dispatcher already claimed (the replicated `attempts` count is nonzero) is beyond the safe sequence window. The dispatcher looks up `submission:<intent-key>`; the record is a definite miss, so it quarantines instead of submitting again. A record that was only queued behind a burst is dispatched normally. | The engine receives no second order, the intent becomes `unknown`, the outbox becomes `quarantined`, and the hold remains reserved. `CancelOrder` can release it during reconciliation; after an `engineAbsent` confirmation the leader console `prune-quarantined` action rejects unbound Submit quarantines in batches and lets the terminal cap prune them. |
| Engine event eviction | `resync_e2e::resync_recovers_events_evicted_before_the_ledger_cursor` | The engine retains only three events; the ledger cursor is older than `oldest_event_id`; the events_bridge archive is replayed over the gap. | The cursor advances to the archive tail and at least the engine's oldest retained event; a second replay leaves the cursor and state hash unchanged, so it neither skips nor duplicates events. |
| Ledger restart during close-only/quarantine | `single_node::close_only_and_quarantine_survive_restart_with_a_replicated_lease` | A target is close-only, one intent is quarantined and another pending intent holds a replicated dispatcher lease; the node snapshots and restarts from the same data directory. | The close-only gate, quarantined outbox, `Unknown` intent, hold, pending intent and lease survive; after restart another worker cannot claim the live lease and the owner can renew it. The engine cursor stays empty. |
| Dispatcher crash between engine write and bind | `dispatch_e2e::committed_place_intent_is_dispatched_and_bound_once` (recovery section) | The engine already contains `intent:60`, while the ledger still has the intent in `PendingSubmit` because the dispatcher died before binding. A new dispatcher recovers it. | The dispatcher resolves the retained engine submission, binds the original sequence, writes no second engine order, and a second pass scans zero records. |
| Archive resync | `resync_e2e::resync_recovers_events_evicted_before_the_ledger_cursor`; `single_node::ledger_cli_resync_replays_a_bridge_archive` | A durable JSONL archive is replayed through `ledger-cli resync` from the replicated cursor. | Duplicate archive lines are skipped, every event is validated through the live-ingestor conversion, the cursor reaches the archive tail, and a rerun is a no-op. |

## Supporting unit/snapshot coverage

- `store::state_machine::v7_snapshot_round_trips_a_quarantined_outbox_and_lease` proves snapshot v7
  preserves the quarantined outbox and replicated lease.
- `store::state_machine::reads_a_v5_snapshot_body_with_the_v6_decoder` and
  `reads_a_v4_snapshot_body_with_the_v6_decoder` prove the older snapshot migrations.
- `state::tests::outbox_claim_is_exclusive_until_expiry_and_clears_on_completion` covers lease
  exclusivity, renewal, target scoping and expiry at the state-machine level.
- `dispatch_e2e::committed_place_intent_is_dispatched_and_bound_once` also covers two concurrent
  dispatcher replicas claiming exactly one record.

## Lab failover check (2026-12-04)

Deleting the elected ledger voter (`kubectl delete pod ledger-ha-2`, leader id 2) while the
order path was live exercised the client's cached leader address. The dispatcher and BFF are
leader-aware; a replicated leader hint carries the voter's pod address, and a replaced pod gets a
new IP. A read that failed against the dead cached leader with `Unavailable` used to keep the
stale address until the process restarted (observed after a roll: one intent stayed pending for
minutes). `dcfc775` treats a transport status as a cache miss, drops the leader and retries the
configured Service endpoint, which re-resolves.

Result of the live check: two baseline IOC placements executed, the leader pod was deleted, then
eight more IOC placements over 16 s **all returned `202` and executed as `cancelled`** (latency
52-103 ms, elevated by the election, no failures). The dispatcher pod was the same before and
after (`restartCount` 0) and logged no `poll failed` or retention warnings. User 9001 ended with
0 held. This is lab evidence, not a `cargo test`; the unit test
`client::tests::leader_cache_survives_a_redirect_but_not_a_transport_failure` pins the cache
behavior.

## Lab matrix (2026-12-08)

The OrbStack cell ran the full `#37d` matrix on ledger `arm64-v45` (then `arm64-v46`), BFF
`arm64-v43`, operator `operator-v140` and engine `k8s-nats-arm64-v12`:

- **HTTP guard.** `SymbolShard.spec.httpWrites: false` was set on the four ledger-enforced shards
  (`fx-eu-01`, `fx-sup-01`, `me-btcusdt`, `me-perp-btcusdt`). Every engine container carries
  `MATCHENGINE_HTTP_WRITES=0`; JSON `POST /write` returned `403 HTTP order writes are disabled;
  use the gRPC MatchEngineApi` on all three `me-btcusdt` pods while the BFF placed, filled and
  cancelled through gRPC.
- **BFF place/fill/cancel.** Users 9101/9102 traded `btcusdt`. A 0.1 BTC maker bid at 50,000 was
  filled for 0.04 BTC by an IOC sell; the remaining 0.06 was cancelled and its hold released. A
  second 0.1 BTC bid at 50,000 then filled 0.03 BTC; after cancelling a separate 0.05 BTC bid at
  49,000 the ledger account matched exactly (BTC 1.07, USDT 93,000 available / 3,500 held, the
  remaining 0.07 BTC of the 50,000 bid), and cancelling that remainder released the last hold.
- **Graceful leader delete.** Deleting `ledger-ha-1` (leader) with the normal grace period during
  a resting maker order moved the leader to `ledger-ha-2`; the in-flight taker and new maker
  intents still applied.
- **Hard leader kill.** Force-deleting `ledger-ha-2` (`--grace-period=0 --force`) during a
  place/fill burst preserved both in-flight `PlaceIntent`s: the 0.02 BTC taker filled and the new
  0.05 BTC maker rested. `ledger-cli reconcile` reported clean, and the BFF, dispatcher and
  ingestor kept `restartCount` 0.
- **Ingestor restart/reconnect.** Deleting `ledger-ha-ingestor-11` together with two engine voters
  made the new ingestor resume at cursor `9407:0`, stall and reconnect through quorum loss, then
  apply a 0.01 BTC fill and advance to `9411:0`. The earlier image roll logged the initial
  `EventsStatus` retry attempts 1 and 2 before starting at the tail, exercising the 100 ms → 2 s
  backoff.
- **Reconcile URI fix.** `ledger-cli reconcile --engine http://...` exposed that
  `raft_addr_from_http` kept the scheme in the host. The helper now strips `http://`/`https://`
  and one trailing slash (unit-tested); the v46 roll reconciled the live cell cleanly with the
  documented URI form.

## Boundaries

- The dispatcher-crash case simulates the crash by writing the deterministic `intent:<id>` order
  directly and leaving the ledger unbound; it does not run a separate OS process that is SIGKILLed
  mid-RPC. The engine dedupe key, not process liveness, is the correctness boundary.
- Submission eviction is represented by the retained-record lookup miss (quarantine path). Filling
  the engine's 262,144-entry submission window in a test would be disproportionate; the engine's
  own `live_submission_records_are_pinned_and_dead_ones_evicted` unit test covers the eviction
  mechanics.
- Archive resync requires the archive to cover the gap. If the bridge was down longer than the
  engine window, the archive is incomplete and an operator must reconcile from another surviving
  copy.
