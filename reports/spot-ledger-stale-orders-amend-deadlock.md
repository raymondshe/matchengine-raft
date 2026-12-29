# Spot ledger: stale engine orders, stuck PENDING_CANCEL/AMEND, and SequenceAlreadyBound loops

Observed 2026-12-29 against the local quickstart stack (`match-quickstart`), target `5` (`spyiusd`), user `1000`.
Relevant services: `quick-spot-ledger-1` / `quick-spot-ledger-1-dispatcher` (console port 7112), `quick-orders`, `quick-spot` engine.

## 1. `pending_amend` is never cleared after an acked amend; `PENDING_CANCEL` then deadlocks forever

### Evidence

Ledger console lookups (`/console/api/ledger/order?target=5&sequence=...`) on the `quick-spot-ledger-1` console:

| engine sequence | order id | state | cancelPending | amendPending | submit | cancel | amend |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | `173511080909280885028862457468908968890` | open | true | true | done | pending | done |
| 15 | `248441892347843880024663389212252728363` | open | true | true | done | pending | done |

`/api/v3/openOrders?symbol=SPYIUSD&userId=1000` reports both rows as `PENDING_CANCEL` indefinitely. A cancel request returns `202 PENDING_CANCEL` but the engine orders remain in the book (`51.02 x15` at seq 1 and `50.96 x33` at seq 15). The ledger stats also show `outboxPending: 3`, `outboxLeases: 3`, `outboxOldestLagSeqs > 2_400_000`.

### Root cause

- `LedgerState::ack_amend_dispatch` (`ledger/src/state.rs`) marks the Amend outbox record `Done` as soon as the dispatcher receives an engine amend response, before the engine `Amended` event confirms the new terms and sequence.
- Confirmation only happens later in event ingestion (`EngineEventKind::Amended` in `ledger/src/state.rs`), and only when the pending terms match `event.price` / `event.volume` and the previous sequence still resolves to the intent.
- If the `Amended` event is missed, dropped, or does not match the pending terms, `pending_amend` stays `Some(...)` forever, while the outbox says `done`, so nothing retries or alerts.
- The dispatcher explicitly defers `Cancel` records while `intent.pending_amend.is_some()` (`ledger/src/dispatch.rs`, coalesced and single-record paths): "Wait for the ingestor's ordered Amended event to confirm the new terms and sequence before cancelling against them." Since `pending_amend` never clears, the cancel outbox record stays `pending` forever.
- There is no console action or API to reject/confirm a stuck pending amend or force a cancel past it.

### Suggested fixes

- Do not close the Amend outbox as `Done` until the ordered `Amended` event (or an engine-state reconciliation) confirms the terms/sequence. Keep an explicit `Dispatched`/`AwaitingConfirm` state instead of `Done`, so recovery can reconcile it.
- Add a bounded reconcile path: if a pending amend has no matching `Amended` event within N seconds, read the engine order by sequence (or client id) and either confirm the observed terms/sequence or reject/release the amend hold.
- Allow `CancelIntent`/cancel dispatch to break an orphaned `pending_amend`: once the engine order is queried and matches either old or new terms, cancel the live engine sequence and clear both flags, instead of deferring forever.
- Expose an operator action (e.g. `reject-amend` / `reconcile-amend`) on `/console/api/ledger/*`.

## 2. Resting engine orders remain after their ledger intents are pruned; public cancel returns 404

### Evidence

`/api/v3/openOrders?symbol=SPYIUSD&userId=1000` returns stale engine orders that have no ledger sequence binding:

- seq `12`: clientOrderId `seq-12`, status `NEW`, SELL `51.16 x31`
- seq `19`: clientOrderId `seq-19`, status `NEW`, SELL `51.14 x24`

Both appear in `/api/v1/book?target=spyiusd` depth. `/console/api/ledger/order?target=5&sequence=12` and `...&sequence=19` both return `found:false`. Public `/api/v1/orders/cancel` fails with:

```
404 "no ledger intent for engine sequence 12"
```

Earlier the same endpoint also returned terminal `FILLED` rows with synthetic `shard-sol-*` client ids (`seq 4`/`5`) while the owner index still listed them; those disappeared later without a corresponding ledger order row.

### Root cause

- `OpenOrderRow`/`exchange_order_from_engine` in `order_system/src/exchange_api.rs` falls back to the raw engine order whenever `exchange_summary_by_sequence` has no ledger summary, synthesizing `clientOrderId = "seq-<sequence>"` and status `NEW`. `user_open_orders` in `order_system/src/state.rs` does not filter out unbound legacy engine orders or engine rows whose ledger summary is terminal.
- `prune_terminal_orders_to` in `ledger/src/state.rs` drops the order, client-key mapping, and `sequence_orders` binding once the 100k terminal cap is exceeded (`terminalOrders: 100000`, `terminalWatermark` in console stats). It does not check whether the engine still has a resting order at that sequence.
- These leftover orders are usually created when an amend/cancel or failed submission leaves the original engine sequence resting while the ledger moves on to a new intent/sequence, or when a terminal intent is pruned before the engine order is gone.
- Because `OrderEntryMode::Ledger` requires a ledger sequence binding in `order_system/src/state.rs::cancel`, the public cancel path cannot cancel the engine order. There is no supported API path to clean them without touching engine state directly.

### Suggested fixes

- In `open_orders_inner_for` / `user_open_orders`, do not emit unbound engine orders as normal `NEW` orders with synthetic `seq-*` ids. Either surface them as an explicit unbound/legacy state for operator cleanup or reconcile them before returning.
- Filter terminal rows in the owner-indexed open-orders path (`is_terminal_order_status`) and ensure the engine removes/filters filled/cancelled orders from `orderbook_orders_by_owner` promptly; earlier `FILLED` rows with `shard-sol-*` ids showed the owner index can lag lifecycle state.
- Keep `sequence_orders` bindings while an engine order can still be live, and/or on retention pruning check engine state and cancel/ignore only after the engine order is gone.
- Allow cancel-by-engine-sequence for an owner-matched resting order with no ledger intent (or add a reconciliation job that binds or cancels orphan engine orders).
- When an amend replaces a sequence, guarantee the old engine sequence is cancelled/removed before dropping its ledger binding, and record/retry the old-sequence cancel.

## 3. Stale submit recovery loops forever on `SequenceAlreadyBound`

### Evidence

`quick-spot-ledger-1-dispatcher` logged every ~0.7-1s (observed continuously for ~10 minutes):

```
ledger outbox dispatch failed error=Ledger("engine submission 3:5 found but bind rejected: Rejected { code: SequenceAlreadyBound }") order=77738532445228897833895613215802461336
ledger outbox dispatch failed error=Ledger("engine submission 3:4 found but bind rejected: Rejected { code: SequenceAlreadyBound }") order=97246172116488835031634266145394323676
```

Eventually both logged `recovered a stale engine submission` with sequences 5 and 4 after the conflicting bindings were pruned/freed. The intent rows were already `cancelled` with `engineSequence` 5/4 in the console after that.

### Root cause

- The stale `Submit` recovery path (`ledger/src/dispatch.rs`, `quarantine_after_seqs` branch) looks up the engine retained submission by deterministic client id `intent:<order_id>` and calls `BindOrder` on the found sequence.
- `LedgerState::bind_order` rejects with `SequenceAlreadyBound` when `(target, engine_sequence)` is already mapped to a different order (`ledger/src/state.rs`). In this case the conflicting old mapping was still retained (or the intent was terminal/cancelled), so the bind could never succeed until the other mapping was pruned.
- The dispatcher treats the rejection as a generic dispatch error, retries the same lookup/bind every tick, and logs a warning each time; there is no quarantine, backoff, or conflict resolution.
- `BindOrder` allows binding a terminal order with no prior sequence, so a recovered stale submission can mutate an already-cancelled intent instead of reconciling the live engine order.

### Suggested fixes

- On `SequenceAlreadyBound`, inspect the conflicting order and the engine order owner/client id: if the conflicting mapping is terminal/prunable, resolve deliberately; if the engine order belongs to a different intent/user, quarantine the stale submit with an explicit reason instead of retrying forever.
- Never bind a terminal intent to a recovered submission; mark the outbox dead/quarantined and reconcile the engine side instead.
- Add backoff and attempt limits to `engine submission found but bind rejected` errors, and emit a single actionable error rather than a per-tick warning.
- Ensure recovery cannot resurrect a cancelled intent or leave its old engine sequence resting.

## Notes

- No changes were made to the venue codebase from `liquidity-rs`; this report documents the defects for the `matchengine-raft` owners.
- The liquidity client now defensively filters terminal/pending-cancel rows and scopes maker cleanup to its own `O-*` client ids, but cannot remove the stuck venue orders above.
