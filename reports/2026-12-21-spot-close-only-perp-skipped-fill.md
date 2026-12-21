# 2026-12-21 exchange findings: spot target close-only latch and perp routed-page skipped fill

Investigated: 2026-12-21 07:40–08:05 UTC against live `match-quickstart`.
Scope: read-only log/source/state inspection plus root-cause reproduction from live
ledger state. No exchange source or live state was changed.

Related local symptoms are recorded in
`/Users/raymond/src/liquidity-rs/reports/2026-12-21-mm-spot-perp-diagnosis.md`.
Prior report `2026-12-17-exchange-mm-ledger-pricer-findings.md` was not touched.

## Summary

1. **Spot `gbpusd` (target 1) has been latched `close_only` since 02:09:32 UTC.**
   The persisted ledger gate is:
   `reason="router could not resolve engine sequence 1174650 within the grace window"`,
   `updatedSeq=37207675`.
   This is the exchange-side spot router/ledger ingestion latch, not a liquidity-rs
   maker failure. The spot maker and trade-sim both correctly receive `target_closed`
   on every placement/amend and keep retrying.
2. **Perpetual trade-sim user 2 is blocked by a skipped engine fill in the perp ledger.**
   Engine sequence `1081497` (order intent `7721601332192684802058`, client id
   `trade-sim-perp-1797825407186-475639`) actually filled `0.001` at `45526.97`
   against sequence `1081489`, but the perp ledger still has the order `Open` with
   `filled_volume=0`. The stale reduce-only order reserves `0.001`, so every new
   reduce-only sell of `>0.0003` fails ledger validation (`InvalidOrder` -> BFF
   `400 invalid_order`). Root cause is a **perp router/ledger cursor-ordering bug**
   that skips a same-page fill when a non-fill posting precedes it.
3. **Secondary venue/network finding:** perp mark checkpoints intermittently go
   stale/unhealthy (`source quorum 1 < 2 after outlier filter`, external
   `gate`/`binance` mark URLs unreachable from the cluster), causing the perp maker
   to see `perp mark is older than 5000 ms, new risk is halted`. This is separate
   from the ledger bug and is an environment/mark-service availability issue.

## 1. Spot target 1 close-only latch

### Evidence collected

- Spot ledger console (`quick-spot-ledger-0`, `GET http://127.0.0.1:7102/console/api/ledger`):
  ```json
  {"seq":37261323,"targets":[{"target":1,"closeOnly":true,
    "reason":"router could not resolve engine sequence 1174650 within the grace window",
    "updatedSeq":37207675}]}
  ```
- Spot engine event log at the referenced sequence is an **amend**, not an unknown
  resting order (`quick-spot-1` event log):
  ```json
  {"event_id":{"log_index":1174445,"ordinal":0},"kind":"amended",
   "order_sequence":1174650,"side":"Sell","previous_sequence":1174618,
   "price":"1.26209","volume":"1"}
  ```
  The ledger has no order bound to sequence `1174650`
  (`/console/api/ledger/order?sequence=1174650` -> `{"found":false,"order":null}`).
  It also has no non-terminal user-1 spot orders; engine book currently has
  `bids:0, asks:1` (the remaining ask is owner `1001`, a baseline demo order at
  `1.3`, not a maker order).
- BFF spot state for `gbpusd`:
  `backend.phase="close_only"`, `backend.tradingStatus="CLOSE_ONLY"`.
- Spot maker log (`liquidity-rs.log`):
  - first `OrderModifyRejected ... reason='target_closed'` at `02:09:32Z`;
  - continuous `OrderRejected target_closed` / `venue halted (target_closed)`
    through `08:04:31Z` (no gap where quoting recovered);
  - trade-sim spot maker records the same `409 Conflict: target_closed`.
- Spot router `quick-spot-router-1` currently runs image
  `matchengine-ledger:0.0.41-rollout`, started `07:10:38Z`, loaded cursor
  `EventId { log_index: 1180944, ordinal: 0 }`.

### Root cause

The old spot router resolved every event in a page against pre-page bindings /
replicated sequence tables. When an order is amended twice in one engine page,
the second `Amended` event references an intermediate sequence that is not yet
bound in the ledger/router view (`1174618 -> 1174650` in this incident). The
router's `route_page` returned `Err(1174650)`; after the 5s unbound-sequence
grace expired, `SpotRouter::close_only()` submitted
`SetTargetStatus { target: 1, close_only: true, reason: ... }` to the ledger.
That status is persisted/replicated Raft state and never clears automatically.
The maker has no way to quote (all places/amends are rejected at the ledger/BFF
gate); cancels alone are allowed.

The current working tree already contains router hardening in
`ledger/src/ingest.rs::route_page` (`overrides` remembers an amended order's new
sequence for the rest of the page and ignores unbound `Amended` events like the
state machine), and the `0.0.41-rollout` router image is running, but the
previously latched **ledger target status** remains `close_only=true` because no
operator `open-target` was performed after the fix was deployed.

### Recovery (operator action, not performed in this investigation)

After confirming the book/cursor are reconciled:
```bash
kubectl -n match-quickstart exec quick-spot-ledger-0 -- \
  ledger-cli --addr 127.0.0.1:7100 open-target --target 1
```
(or POST console `/console/api/ledger/target-status` with
`{"target":1,"close_only":false,"reason":"operator reopen"}` and
`X-Console-Action`). Then verify target status is `closeOnly:false` and the
maker resumes. The spot maker retries every 30s, so no restart should be needed;
its repeated `venue halted` logs are expected while the gate is latched.

### Recommended exchange fix / tests

- Keep the per-page amended-sequence override in the spot router and add a
  regression test covering **two amends of one order in the same page followed by
  a fill** (the exact `1174618 -> 1174650` sequence).
- Add an operator/rollout check that reports any retained `closeOnly` targets
  after a router image rollout so latched gates are reopened explicitly rather
  than silently leaving a venue down.

## 2. Perp skipped fill -> stale reduce-only reservation -> `invalid_order`

### Evidence collected

- Engine event at `log_index=1081102`, `ordinal=1` (retained in `quick-perp-1`
  event log):
  ```json
  {"event_id":{"log_index":1081102,"ordinal":1},"kind":"fill",
   "order_sequence":1081497,"side":"Sell","counterparty_sequence":1081489,
   "price":"45526.97","volume":"0.001","quote_volume":"45.52697"}
  ```
  The immediately preceding event at `log_index=1081102, ordinal=0` is
  `kind:"rested"` for `order_sequence:1081496`.
- Perp ledger order intent `7721601332192684802058` (console lookup):
  ```json
  {"engine_sequence":1081497,"filled_volume":"0","price":"45526.97",
   "side":"Sell","state":"Open","reduce_only":true,"user":2,"volume":"0.001",
   "created_seq":5593289,"updated_seq":5593297}
  ```
  BFF `/fapi/v1/order` / `/fapi/v1/allOrders` for user 2 reports status `NEW`,
  `isWorking:true`, `executedQty:0`, `timeInForce:"IOC"` for this order, while
  the engine had already filled it.
- Perp ledger posting receipts (`Read` gRPC / console state):
  - `posting:1:1081102:0 => true` (the `Rested` posting was applied)
  - `posting:1:1081102:1 => false` (the fill event was **never applied or
    recorded in `seen_fills`**)
  - `binding:1:1081497` exists: cell 0, order `7721601332192684802058`, user 2.
- Perp ledger user-2 state: position `0.0013` long, no open BFF orders,
  `available=99195.67`, `held=19.26698`; the stuck reduce-only order reserves
  `0.001`.
- Simulator log (`trade-sim.log`):
  - 03:56:51 `trade sim perp btcusdt-perp Sell 0.001 @ 45526.97
    reduce_only=true -> pending_submit`;
  - from 03:57:49 onward repeated `BFF error (400 Bad Request): invalid_order`
    (385 recovery retries by 07:58; 3,449 `invalid_order` lines in the log).
- Placement validation that converts this into `invalid_order`
  (`perp_ledger/src/state.rs::place_intent`):
  ```rust
  if reduce_only
      && (current == Fixed::ZERO
          || current.raw().signum() == side.sign()
          || volume + reserved > current.abs())
  {
      return Err(PerpErrorCode::InvalidOrder);
  }
  ```
  `reserved` comes from `reserved_reduce_volume(user, instrument, side, order_id)`;
  the stuck `Sell 0.001` order contributes `0.001`, so any new reduce-only sell
  with `volume > 0.0003` plus `0.001` exceeds current long size `0.0013` and is
  rejected before touching state. Sizes `0.0001` can still pass, which is why
  occasional legacy fills worked while the simulator's normal `0.0008`/`0.001`
  sells fail every cycle.

### Root cause

In `perp_ledger/src/ingest.rs::route_page`, multi-cell routing classifies
events as:

- `Rested` / `Cancelled` / `Amended` / etc. -> `RouterOp::Postings`
  (per-cell `ApplyPerpPostings` postings)
- same-cell `Fill` -> `RouterOp::Events` (full `ApplyPerpEvents` page)

For the page containing `log_index=1081102`, event order is:
`ordinal0 Rested(1081496)` -> `Postings` op, then `ordinal1 Fill(1081497)` ->
`Events` op. `router_commands` submits both commands in that order in one
`submit_batch`, but for the `Postings` op it passes the **whole-page cursor**
(`page_cursor`), not the posting's own event id:

```rust
// perp_ledger/src/ingest.rs::router_commands (current source, lines ~888-895)
RouterOp::Postings(postings) => {
    posted += postings.len();
    commands.push(PerpCommand::ApplyPerpPostings {
        target, engine_id,
        cursor,          // whole-page cursor, e.g. last event of the page
        postings,
    });
}
```

`PerpState::apply_postings` then advances the cell's durable engine cursor to
`last.max(cursor)` (current `perp_ledger/src/state.rs`, line ~3223), i.e. to the
end of the page even though the postings command only covered early events. The
next command in the same batch, `ApplyPerpEvents` for the `Fill(1081102,1)`,
then runs `apply_events` with `engine_cursors` already past that event id, so
the fill is treated as an out-of-order/already-seen skip in both the projection
and apply loops. It never records `seen_fills` and never calls
`apply_fill_to_order`.

This is why the engine has a fill but the perp ledger has `Open`/`filled_volume=0`;
the stale order remains in `reduce_reserved`, and every later reduce-only sell
larger than the residual capacity returns `invalid_order`.

The spot ledger already does this correctly in
`ledger/src/ingest.rs::apply_cell_page`: each `ApplySpotPostings` gets
`postings.last().map_or(page_cursor, |p| p.event_id)`, and a final empty
`ApplySpotPostings { cursor: page_cursor, postings: [] }` advances the cursor
after all local ops. The perp router lacks that split.

### Recovery for the current stuck user-2 order

Once the exchange fix/rollout is ready, clear the stale ledger order (its engine
order no longer exists, so an engine cancel is expected to resolve as
`OrderNotFound` and settle the ledger locally):
```bash
kubectl -n match-quickstart exec quick-perp-ledger-0 -- \
  perp-cli --perp-addr 127.0.0.1:7200 cancel --order-id 7721601332192684802058
```
Verify the order becomes terminal and `reduce_reserved`/`held` are released; the
existing trade-sim retry loop should then place its next reduce-only sell
successfully. Do not patch only the user-2 position/size by hand; that would
mask the ledger/engine divergence.

### Recommended exchange fix / tests

1. In `perp_ledger/src/ingest.rs::router_commands`, give each
   `ApplyPerpPostings` the event id of its own last posting
   (`postings.last().map_or(cursor, |p| p.event_id)`), matching spot's
   `apply_cell_page`; advance to `page_cursor` only with a final empty
   `ApplyPerpPostings` (or otherwise ensure a non-final postings command cannot
   move the cursor past later `Events` in the same page).
2. Alternatively make `apply_postings` record/advance to the maximum
   `posting.event_id` actually included rather than `cursor` when postings are
   non-empty, and keep `page_cursor` for the final empty cursor command; ensure
   event ordering is monotonic across both command kinds.
3. Add regression tests:
   - same-cell page `[Rested, Fill]` (and `[Amended, Fill]`) applies both and
     `posting_applied(target, log_index, 1) == true`;
   - cross-cell page with postings and same-cell fills in both orders does not
     skip any fill;
   - a test asserting a page's fill is never dropped when a non-fill posting for
     an earlier log_index/ordinal is applied first in the same batch.
4. After deploying, verify `posting:1:1081102:1 == true`, order `1081497` reaches
   its terminal state from the engine fill, and existing stuck orders are cleared
   with the operator command above.

## 3. Secondary: perp mark staleness / external mark sources

Not the cause of the spot close-only latch or the `invalid_order` loop, but it
is currently pausing perp maker risk updates intermittently:

- `quick-perp-ledger-mark-1` logs repeatedly:
  - `mark source unreachable venue="gate" url=https://api.gateio.ws/...`
  - `mark source unreachable venue="binance" url=https://fapi.binance.com/...`
  - `mark unhealthy instrument=1 epoch=1797840098847 reason=source quorum 1 < 2 after outlier filter`
- Mark checkpoint can be ~4s old against the 5000ms `max_mark_age_ms`, while
  the maker logs:
  - `OrderModifyRejected ... reason='perp mark is older than 5000 ms, new risk is halted'`
  - `venue temporarily unavailable (perp mark is older than 5000 ms, new risk is halted); retrying in 30000ms`
- The host also cannot reach `fapi.binance.com` (curl code 000), while
  `api.gateio.ws` responds 200 from the host; this points to external/egress
  mark-source availability rather than a bug in the local perp maker or
  simulator. If the cluster cannot reliably reach at least two configured mark
  venues, either restore egress/allowlisting or configure a reachable/internal
  mark source/quorum so checkpoints stay fresher than 5s.

## Timeline (UTC)

- `02:09:00–02:09:32`: spot amend storm; first `target_closed` rejection at
  `02:09:32` (`updatedSeq=37207675`).
- `03:56:51`: trade-sim perp Sell `0.001 @ 45526.97` reduce-only -> BFF
  `pending_submit`; engine fill at `log_index=1081102, ordinal=1`; ledger skips
  fill.
- `03:57:49` onward: trade-sim repeated `400 invalid_order` (same user 2
  position/reservation).
- `07:10–07:33`: `0.0.41-rollout` images deployed for spot router/perp
  router/order-system; latched spot target status and stale perp ledger order
  persisted through restart.
- `08:04`: spot target 1 still `close_only=true`; perp order `1081497` still
  `Open/filled_volume=0`; trade-sim still retrying `invalid_order`.
