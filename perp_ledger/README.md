# Perpetual ledger

The perp ledger is a separate OpenRaft group from the spot ledger. It owns
perp collateral, positions, perp order intents/outbox, mark checkpoints and —
in later slices — funding, liquidation and insurance. The spot ledger remains
untouched; USDT moves only through the idempotent collateral bridge.

**Status:** foundation + BFF integration + the dispatcher/ingestor vertical
slice are landed. The BFF reserves perp margin through the ledger and returns a
durable pending result; `perp-dispatcher` is the sole engine writer and
`perp-ingestor` applies ordered engine events, so fills update positions. The
next slice is the full position/margin core, followed by the spot↔perp bridge,
the index/mark service and funding/liquidation/ADL. **Perpetual is the next
build priority.**

## What is implemented

- **Raft/WAL/snapshot:** the optimized `matchengine-raft` `LogStore` plus a
  perp state machine with its own snapshot schema (`MRPPSNAP`, v1), CRC,
  atomic temp-file rename and directory fsync.
- **Wire schema v1:** versioned postcard commands/responses. It is not the spot
  ledger's v6 and the two services roll independently.
- **Instruments:** `InstrumentSpec` with price/qty ticks, leverage/margin tiers,
  funding parameters, fees, position/order caps, price band and insurance pool.
- **Collateral:** perp available/held USDT buckets and holds.
- **Bridge half:** `CreditCollateral` / `DebitCollateral` are idempotent by
  `transfer_id`. The spot escrow/transfer worker is a later slice.
- **Perp intents/outbox:** `PlacePerpIntent` reserves isolated margin and
  creates the order + submit outbox; `BindPerpOrder`,
  `RejectPerpOrder`/`CancelPerpOrder`/`ExpirePerpOrder`, and
  `CancelPerpIntent` are supported.
- **Engine events:** ordered `ApplyPerpEvents` with a basic linear position
  update (increase/reduce/flip, realized PnL, fees) and per-target cursor.
- **Marks:** `SetMarkCheckpoint` is an optional coarse read/backstop record.
  Normal placements/fills carry **no mark**; a future risk decision carries the
  mark it used. Mark ticks are never a WAL stream.
- **Read surface:** account, order, position(s), positions for a user,
  instrument, mark, pending outbox and stats through `LedgerApi.Read`.
- **Client:** `perp_ledger::client::PerpLedgerClient` (submit/batch, account,
  order, order-by-sequence, instrument, positions, mark and event apply) is
  used by the order-system BFF for `perpLedgerAddr` targets.
- **Dispatcher:** `perp-dispatcher` reads the pending submit/cancel outbox,
  rebuilds the stored `engine_order`, calls the engine gRPC API and appends
  `BindPerpOrder`/`RejectPerpOrder`/`CancelPerpOrder`. The deterministic
  `perp-intent:<id>`/`perp-cancel:<id>:<seq>` keys make duplicate attempts safe.
- **Ingestor:** `perp-ingestor` consumes the engine event log through the gRPC
  `MatchEngineApi.Events` RPC, converts `MatchEvent` pages to `ApplyPerpEvents`
  and persists the cursor. It retries an unbound sequence within a bind grace.

## Commands

```text
Noop
ConfigureInstrument { spec }
CreditCollateral { transfer_id, user, asset, amount }
DebitCollateral { transfer_id, user, asset, amount }
PlacePerpIntent { order_id, client_key, user, instrument, side, price,
                  volume, leverage, reduce_only, hold_id, hold_amount, engine_order }
CancelPerpIntent { order_id }
BindPerpOrder { order_id, engine_id, engine_sequence }
RejectPerpOrder / CancelPerpOrder / ExpirePerpOrder { order_id }
ApplyPerpEvents { target, engine_id, events }
SetMarkCheckpoint { epoch, marks }
Batch { commands }
```

`ApplyPerpEvents` resolves order sequences to perp orders. A fill updates both
the taker and the maker order/position; a terminal event releases the remaining
order hold. The page is validated before mutation so a bad sequence does not
leave a partial cursor.

## Run

Perp ledger:

```sh
cargo run --bin perp-ledger -- \
  --id 1 \
  --api-addr 127.0.0.1:7200 \
  --raft-addr 127.0.0.1:7201 \
  --data-dir /tmp/matchengine-perp-ledger \
  --init
```

Dispatcher (sole engine writer) and ingestor (ordered fills → positions):

```sh
cargo run --bin perp-dispatcher -- \
  --ledger-addr 127.0.0.1:7200 \
  --engine 1=127.0.0.1:21003=1

cargo run --bin perp-ingestor -- \
  --ledger-addr 127.0.0.1:7200 \
  --engine 127.0.0.1:21003 \
  --engine-id 1 \
  --target 1 \
  --instrument 1
```

Start the ingestor before placing the first perp order, or pass
`--start-at-oldest`; without a persisted cursor the default starts at the
engine tail.

The API is the gRPC `LedgerApi` (protobuf envelope, postcard payloads). The
optional `Read` key surface is JSON for operator/UI reads:

```text
stats
instrument:<id>
position:<user>:<instrument>
positions:<user>
account:<user>:<asset>
mark:<instrument>
outbox:<limit>
```

## Verify

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --all -- --check
```

The end-to-end tests cover two paths: the gRPC state-machine path (configure,
credit, place/bind, apply a fill, read both positions, snapshot/restart) and the
full dispatcher→engine→ingestor→position pipeline (`perp_pipeline.rs`). The
state-machine test round-trips collateral, a filled position and the snapshot
header.

## Next slices (priority order)

1. **Position/margin core** — full isolated margin lifecycle, PnL, funding
   index, per-instrument risk index and the 1M-position benchmark.
2. **Spot escrow + collateral bridge worker** — idempotent spot↔perp transfers
   and escrow-vs-liability reconciliation.
3. **Index/mark service + funding/liquidation/ADL** — live marks, funding
   sweeps, incremental liquidation, grouped insurance and `decision_id` replay
   (decision-gated by D2/D4/D6/D8).
4. **Multi-target coalescing + replicated outbox leases** — the current
   dispatcher/ingestor is one target per process with the ordinary pending page;
   add leases and cross-target batching for 1,000-target fleets.
5. **`PerpLedgerService` control-plane CRD** and the perp terminal flow.
