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
| Engine submission eviction | `dispatch_e2e::committed_place_intent_is_dispatched_and_bound_once` (quarantine section) | A Pending outbox record is beyond the safe sequence window. The dispatcher looks up `submission:<intent-key>`; the record is a definite miss, so it quarantines instead of submitting again. | The engine receives no second order, the intent becomes `unknown`, the outbox becomes `quarantined`, and the hold remains reserved. `CancelOrder` can release it during reconciliation. |
| Engine event eviction | `resync_e2e::resync_recovers_events_evicted_before_the_ledger_cursor` | The engine retains only three events; the ledger cursor is older than `oldest_event_id`; the events_bridge archive is replayed over the gap. | The cursor advances to the archive tail and at least the engine's oldest retained event; a second replay leaves the cursor and state hash unchanged, so it neither skips nor duplicates events. |
| Ledger restart during close-only/quarantine | `single_node::close_only_and_quarantine_survive_restart_with_a_replicated_lease` | A target is close-only, one intent is quarantined and another pending intent holds a replicated dispatcher lease; the node snapshots and restarts from the same data directory. | The close-only gate, quarantined outbox, `Unknown` intent, hold, pending intent and lease survive; after restart another worker cannot claim the live lease and the owner can renew it. The engine cursor stays empty. |
| Dispatcher crash between engine write and bind | `dispatch_e2e::committed_place_intent_is_dispatched_and_bound_once` (recovery section) | The engine already contains `intent:60`, while the ledger still has the intent in `PendingSubmit` because the dispatcher died before binding. A new dispatcher recovers it. | The dispatcher resolves the retained engine submission, binds the original sequence, writes no second engine order, and a second pass scans zero records. |
| Archive resync | `resync_e2e::resync_recovers_events_evicted_before_the_ledger_cursor`; `single_node::ledger_cli_resync_replays_a_bridge_archive` | A durable JSONL archive is replayed through `ledger-cli resync` from the replicated cursor. | Duplicate archive lines are skipped, every event is validated through the live-ingestor conversion, the cursor reaches the archive tail, and a rerun is a no-op. |

## Supporting unit/snapshot coverage

- `store::state_machine::v6_snapshot_round_trips_a_quarantined_outbox_and_lease` proves snapshot v6
  preserves the quarantined outbox and replicated lease.
- `store::state_machine::reads_a_v5_snapshot_body_with_the_v6_decoder` and
  `reads_a_v4_snapshot_body_with_the_v6_decoder` prove the older snapshot migrations.
- `state::tests::outbox_claim_is_exclusive_until_expiry_and_clears_on_completion` covers lease
  exclusivity, renewal, target scoping and expiry at the state-machine level.
- `dispatch_e2e::committed_place_intent_is_dispatched_and_bound_once` also covers two concurrent
  dispatcher replicas claiming exactly one record.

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
