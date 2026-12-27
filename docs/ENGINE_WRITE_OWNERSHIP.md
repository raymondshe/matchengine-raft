# Engine-write ownership and order-entry handoff

Status: **implemented 2026-12-04** (#37e decision, #37f implementation).

## Decision

The order-system BFF must not submit order mutations to the matching engine. For ledger-enforced
order entry, the BFF talks to the ledger only:

1. BFF writes `PlaceIntent` / `CancelIntent` / `AmendIntent` to the ledger.
2. The ledger records the intent, hold and replicated outbox record in one Raft entry.
3. The ledger dispatcher is the **only** engine writer. It claims the outbox record with a
   replicated lease and calls the engine with the deterministic `intent:<id>`, `cancel:<id>` or
   `amend:<id>` key.
4. The dispatcher binds the engine sequence or records the rejection/terminal state.
5. The BFF returns `202 Accepted` with the intent location as soon as the durable intent exists.
   The dispatcher's engine write and the ingestor's settlement are **execution**, not placement;
   a client that needs the engine sequence synchronously opts into waiting with
   `--order-wait-ms`. A single placement may override it with the optional `wait_ms` body field
   (0..=2000, capped at 2 s); the synthetic `ledger-probe` uses `wait_ms: 0` for the live 202 path; the
   ledger-order-entry test uses `wait_ms: 50` with the dispatcher stopped to force the positive
   timeout branch.

This is the **single-writer** path: one durable engine writer, and placement is the reservation.

## Why

The migration path is:

```text
BFF -> PlaceIntent -> engine Place -> BindOrder
```

That makes the BFF and the recovery dispatcher two independent engine writers. The deterministic
engine key prevents duplicate orders, but it does not order the ledger bind against the ingestor:
the ingestor can observe the fill before `BindOrder` commits. The 5-second `UnknownSequence` grace
absorbs the normal race, but the ownership boundary is still implicit.

The ledger cannot call the engine from `apply` — Raft apply must stay deterministic and do no
external I/O. Therefore the only place for engine submission is the outbox worker. Making that
worker the sole writer is the smallest change that gives one ordering contract:

- one durable submission path per intent;
- the replicated `ClaimOutbox` lease prevents two dispatchers from claiming the same record across
  a leader change;
- the BFF no longer needs a second engine mutation client;
- ambiguous engine results are resolved by the dispatcher with the same deterministic key and,
  after the dedupe window, by the quarantine/resubmit procedure.

## Handoff contract

### Place

```text
BFF                         Ledger                         Dispatcher                    Engine
 | PlaceIntent -------------> |                                 |                          |
 |                           | intent + hold + PendingSubmit   |                          |
 | <---- intent_id/state ---- |                                 |                          |
 |                           | <------ ClaimOutbox(worker) ---- |                          |
 |                           | ------ claimed record ---------> |                          |
 |                           |                                 | Place(intent:<id>) -----> |
 |                           |                                 | <------ sequence -------- |
 |                           | <------ BindOrder(sequence) ---- |                          |
 | GetOrder(poll) ---------> |                                 |                          |
 | <---- Open/sequence ------ |                                 |                          |
```

- `PlaceIntent` is idempotent by `(user, target, client_order_id)`. A retry returns the original
  intent; it never creates a second hold or a second engine order.
- The BFF returns `202` immediately after `PlaceIntent` commits (`--order-wait-ms 0`, the
  default). A positive `--order-wait-ms` opts into waiting up to that deadline for `Open`,
  `PartiallyFilled`, `Filled`, `Cancelled`, `Expired` or `Rejected`, polling `GetOrder`
  adaptively (250 µs, 500 µs, 1 ms, 2 ms, 5 ms, then 10 ms) so a fast bind is observed without a
  fixed poll quantum or hot-spinning.
- A still-`PendingSubmit` intent returns `Location: /demo/api/orders/{intent_id}` for polling.
- The BFF never turns a timeout into a new intent or a direct engine write.

### Cancel and amend

`CancelIntent` and `AmendIntent` use the same outbox and dispatcher. By default the BFF returns the
`pending_cancel` / `pending_amend` state as soon as the intent commits. With a positive
`--order-wait-ms` it waits for the terminal/open state in the same way. An amend that re-inserts
under a new sequence is bound by the dispatcher from the engine's `Amended` event; the BFF does not
bind it.

### Reads

Market-data reads, book reads and the reference price used to size a hold may still go to the
engine. The single-writer rule applies to **mutations**, not reads. The ledger remains the authority
for holds, intents and settlement.

## Implementation status

- `order_system` resolves `auto` to `Ledger` whenever the target has a `ledgerAddr`, so the
  default is ledger-only entry. `--order-entry inline` (or per-target `"orderEntry":"inline"`)
  restores the migration path.
- `place_ledger` returns `202` once `PlaceIntent` commits; it does not wait for the dispatcher by
  default. A positive `--order-wait-ms` waits on `GetOrder` for the bind. Cancel/amend return
  `state=pending_cancel` / `pending_amend` on the same rule; a positive wait makes them block for
  the outbox result.
- `place_batch` covers spot, perpetual and delivery targets. It validates every ticket, reserves
  all intents in one ledger `SubmitBatch` per user shard, and in the inline fallback writes one
  engine `Batch` and binds every resting sequence with one ledger batch; ledger-mode results are
  per-item `pending_submit` (or bind results after a positive wait). `cancel_batch` records all
  cancels in one ledger `SubmitBatch` in ledger mode for spot/perp/delivery; inline perp/delivery
  fall back to sequential engine cancels. Options `/options/v1/orders/batch` and
  `/eapi/v1/batchOrders` group valid commands per options ledger into one `SubmitBatch` (cross
  contracts allowed) with item-local errors; scoped options mass-cancel batches each page and
  `/options/v1/orders/cancel/batch` cancels explicit ids across contracts with one `SubmitBatch`
  plus one `WaitOrders` terminal watch per ledger. Batch amend is not provided; use batch cancel +
  batch place to replace ladders.
- The dispatcher defaults to `--grace-ms 0` and `--poll-ms 25`. `run_once` checks the local pending
  page before appending a replicated `ClaimOutbox`, so an idle dispatcher does not write a Raft
  entry on every poll.
- The end-to-end acceptance test is
  `order_system/src/ledger_order_entry_test.rs::ledger_only_place_is_submitted_once_by_the_dispatcher`:
  the BFF places, amends and cancels through the ledger, the dispatcher writes exactly one engine
  order, a duplicate client key returns the bound sequence without a second write, and the cancel
  terminal event finishes the intent.
- `SymbolShard.spec.httpWrites: false` renders `MATCHENGINE_HTTP_WRITES=0` on the engine pods;
  the operator's `ConfigureSymbol` path stays available over HTTP, but every order mutation must
  use the gRPC API. Set it once the BFF, dispatcher and ingestor are the only writers.
- `order_system/src/exchange_api.rs` exposes a borrowed, unsigned Binance-style `/api/v3/*` adapter
  (`order`, `openOrders`, `account`, `exchangeInfo`, `time`) over the same path. It does not call
  Binance or use Binance credentials; signed auth is #37g.
- Live lab (2026-12-04): ledger `arm64-v32` and order-system `arm64-v33` are rolled; every BFF
  target starts `[ledger]`. A borrowed GBPUSD buy filled at 1.122, a resting 1.00 buy appeared in
  `openOrders`, and `DELETE` by `origClientOrderId` removed it.

## Failure rules

| Condition | Behaviour |
|---|---|
| Engine accepts, dispatcher crashes before bind | Outbox stays `PendingSubmit`; a new dispatcher claims after lease expiry and retries with the same engine key. Engine dedupe returns the original sequence. |
| Engine result is ambiguous/timeout | No bind; retry with the same key. Do not release the hold. |
| Engine submission key likely evicted | The dispatcher looks up `submission:<intent-key>`; a retained record is bound, a definite miss is quarantined (`Unknown`, hold retained) for rebind/cancel-intent. |
| Ingestor sees a fill before bind | The 5-second `UnknownSequence` grace retries the page; a genuinely unbound fill still closes the target. |
| Dispatcher unavailable | BFF intents remain pending and return `202`; order entry is degraded, not duplicated. |
| Target close-only | `PlaceIntent`/`AmendIntent` return `409 target_closed`; cancels still pass. |
| BFF retry after timeout | `client_order_id` returns the existing intent; no second engine order. |

## Landed implementation (#37f)

1. `LedgerEnforcement` waits on the additive `WaitOrders` applied-sequence watch RPC
   (`wait_for_submit`, `wait_for_cancel`, `wait_for_amend`, batched `wait_for_submits`) with
   per-order predicates and the read-your-writes barrier; perp, delivery and options waits use the
   same watch and per-shard batching. The ingestor confirms and binds an amended order in one
   `Amended` apply, so the spot amend path returns that settled view without a fixed settle sleep.
   Older ledgers that return `Unimplemented` fall back to the adaptive `GetOrder`/`GetOrders` poll
   schedule (250 µs→10 ms), and the ledger wire/snapshot versions are unchanged.
2. BFF mutation paths:
   - `place_ledger` calls only `PlaceIntent` and waits; the inline engine `Place` is behind
     `--order-entry inline`.
   - `cancel`/`amend` call `CancelIntent`/`AmendIntent` and wait.
   - Placement returns `202` + `Location` while `PendingSubmit`; cancel/amend return a pending
     state until their routes gain a `202` shape.
   - Ledger rejections (`insufficient_funds`, `target_closed`, `duplicate_client_key`, …) map to
     the existing desk errors.
3. The engine gRPC client is reads/reference price only on the ledger path; the migration flag
   keeps mutation client construction for rollback.
4. The dispatcher is the order-entry dependency: per-target lease/HPA (#37b), health and
   pending-age metrics remain the production follow-ups.
5. Batch placement reserves/fans out through the dispatcher and reports per-item intent state;
   atomic ledger batching remains #41b.
6. `ORDER_ENTRY_MODE=ledger|inline|auto` (and per-target `orderEntry`) selects the path. The lab
   runs `auto`, which is ledger for every target that carries `ledgerAddr`.
7. Acceptance:
   - BFF writes an intent and the engine receives exactly one order from the dispatcher;
   - duplicate BFF retry returns the original intent/sequence;
   - dispatcher crash between engine write and bind recovers without a second order (existing
     `dispatch_e2e` / `docs/spot/LEDGER_RECOVERY_MATRIX.md`);
   - a wait deadline returns `202` and the status poll succeeds (the pending state is exercised by
     the cancel test; placement uses the same view);
   - target close-only rejects place/amend but allows cancel;
   - batch placement has one engine writer per intent;
   - a leader change during a pending intent does not duplicate it (the replicated claim lease is
     covered by `single_node`).

## Rejected alternatives

- **Keep the inline BFF write.** Lowest latency, but keeps two engine writers and the bind/ingest
  race. Acceptable only as a temporary migration path.
- **Synchronous bind in the BFF.** Lowest per-request client complexity, but it makes placement
  latency include the dispatcher's serialized engine write. Opt in with
  `--order-wait-ms`; it is not the default.
- **Wait for the dispatcher in the default path.** Rejected on 2026-12-04: the reservation is the
  placement, and the dispatcher bind plus settlement is execution. Waiting conflates the two and
  caps placement throughput at the single dispatcher's rate.
- **Call the engine from ledger `apply`.** Rejected: Raft apply must be deterministic and performs
  no external I/O.
- **A third order-entry service.** Rejected for now: the ledger outbox already provides the durable
  queue and the dispatcher already provides idempotent engine submission.

## Consequences

- The dispatcher becomes part of the order-entry critical path; #37b/#39a capacity and health work
  must land before production.
- The BFF gains a `202`/poll path and a configurable wait deadline.
- Fast synchronous entry costs one ledger round trip plus a dispatcher wake-up; the dispatcher
  should be notified (or poll tightly) rather than adding a fixed 100 ms delay.
- The quiescent dispatcher still claims pages periodically; the replicated claim is a Raft write.
  A future fast path can use a short-lived claim only when pending records exist.
