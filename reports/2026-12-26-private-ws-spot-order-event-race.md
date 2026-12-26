# 2026-12-26 spot private WS loses resting/amended order frames and clientOrderId

Observed from `liquidity-rs` private-stream benchmark against the local lab
(`matchengine-order-system:0.0.41-latency2`, single/two `quick-orders`
replicas, `fast1` ledgers):

- `scripts/bench_private_ws_latency.py --products spot,perp,delivery,options
  --iterations 30` (raw: `liquidity-rs/reports/2026-12-26-private-ws-latency-raw.json`).
- Probe user 2, far post-only spot orders on `gbpusd`, one place/amend/cancel
  cycle per iteration, fresh private socket
  `/api/v1/private/stream?target=gbpusd&listenKey=...`.
- Perp (`btcusdt-perp`), delivery (`btcusd-270326`) and options
  (`QQQ-270212-670-C`) were also run as controls.

## Result

| Product | place WS missing | place `clientOrderId` correct | amend WS missing | cancel WS missing |
|---|---:|---:|---:|---:|
| spot | **3 / 30** | **5 / 27 delivered** (22 frames had `"0"`) | **1 / 30** | 0 / 30 |
| perp | 0 / 30 | 30 / 30 | 0 / 30 | 0 / 30 |
| delivery | 0 / 30 | 30 / 30 | 0 / 30 | 0 / 30 |
| options | 0 / 30 (patches) | 30 / 30 | 0 / 30 (done) | 0 / 30 (done) |

An earlier shorter spot run with the same socket showed **5 / 10** resting
events missing within 2 s. The delivered spot resting frame had
`c: "0"` / `clientOrderId: "0"` while the amend and cancel frames for the same
order carried the real `wsp-...` id once the ledger binding existed:

```
+9.468ms {"e":"executionReport","c":"0","clientOrderId":"0",
          "x":"NEW","X":"NEW","k":"rested","i":2271542,"p":"1.285"}
+10.260ms {"e":"executionReport","c":"wsp-73ac90-spot", ... "k":"amended", ...}
```

Missing normalized frames were absent from the socket entirely (not just
missing `clientOrderId`); no user-scoped `{"type":"events"}` frame was sent for
them either.

## Root cause

`order_system/src/event_hub.rs::normalize_events` resolves every non-fill event
through `order_context` -> `EngineBackend::stream_order`
(`order_system/src/state.rs:2417`).

For spot:

1. `stream_order` tries `ledger.view_by_sequence(sequence).await` **once**
   (`state.rs:2468-2485`).
2. When the engine event watcher sees `Rested`/`Amended` before the ledger's
   bind/confirm entry is visible, that lookup returns `None`.
3. It then falls back to `self.full_book()` (`state.rs:2486`), which:
   - returns the 1 s-TTL cached full-book snapshot (`FULL_BOOK_CACHE_TTL`,
     `state.rs:139`, `full_book_at` around `state.rs:2678`), which can predate
     the new sequence; and
   - even when the order is present, builds `StreamOrder` with
     `client_order_id: None` and `client_key: u128::from(order.id)`
     (`state.rs:2494-2496`) — for spot this produces the synthetic
     `clientOrderId: "0"` seen above.
4. If the cached book also does not contain the sequence, `stream_order`
   returns `None`; `normalize_events` (`event_hub.rs:1068-1100`) then neither
   appends an order update nor adds the event to `events_by_user`. Because the
   desk private path is not `broadcast_all`, the subscriber receives neither a
   normalized `executionReport` nor the user `events` page for that event.

Perp and delivery (`state.rs:2418-2467`) already retry `order_for_sequence`
four times with `crate::poll::retry_delay`, which explains why their resting
frames were 30/30 with correct client ids. Options uses its separate ledger
feed (`options_private.rs`).

## Suggested fix

1. Add the same bounded retry/bind wait to the spot `ledger.view_by_sequence`
   path that perp/delivery use, before falling back to the cached full book.
2. Do not emit a fabricated `clientOrderId` (`"0"`); if the ledger view is
   temporarily unavailable, either wait/retry for it or mark the event as
   unresolved instead of using an unrelated `client_key`.
3. When normalized resolution still fails, send the user-scoped raw
   `events` page (or a retryable/raw event) instead of silently dropping the
   event for desk stream subscribers.

## Verification

Rerun `python3 scripts/bench_private_ws_latency.py --products spot
--iterations 30` (pause `trade_sim` first; it shares probe user 2). Expected:
`place` and `amend` missing counts 0 and `place_client_id_not_preserved` 0,
with all 30 resting frames matching the submitted `client_order_id`.
