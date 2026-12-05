# Perpetual ledger

The perp ledger is a separate OpenRaft group from the spot ledger. It owns
perp collateral, positions, perp order intents/outbox, mark checkpoints and —
in later slices — funding, liquidation and insurance. The spot ledger remains
untouched; USDT moves only through the idempotent collateral bridge.

**Status:** foundation + BFF integration landed. It boots, elects, snapshots,
restarts and serves the perp write/read API; the order-system BFF can reserve
perp margin and bind/cancel perp orders through it. **Perpetual is the next
build priority.** The next slice is the standalone dispatcher + event ingestor
so engine fills update positions without the BFF writing the engine; funding,
liquidation and the spot↔perp bridge worker follow.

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

## Commands

```text
Noop
ConfigureInstrument { spec }
CreditCollateral { transfer_id, user, asset, amount }
DebitCollateral { transfer_id, user, asset, amount }
PlacePerpIntent { order_id, client_key, user, instrument, side, price,
                  volume, leverage, reduce_only, hold_id, hold_amount }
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

```sh
cargo run --bin perp-ledger -- \
  --id 1 \
  --api-addr 127.0.0.1:7200 \
  --raft-addr 127.0.0.1:7201 \
  --data-dir /tmp/matchengine-perp-ledger \
  --init
```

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

The end-to-end test starts a one-voter Raft node, configures an instrument,
credits two users, places/binds two orders, applies a fill, and reads both
positions over gRPC. The state-machine test round-trips collateral, a filled
position and the snapshot header.

## Next slices (priority order)

1. **Perp dispatcher + event ingestor** — the dispatcher becomes the sole engine
   writer; the ingestor applies ordered pages so fills update positions. This is
   the next vertical slice and removes the BFF inline engine write.
2. **Position/margin core** — full isolated margin lifecycle, PnL, funding
   index, per-instrument risk index and the 1M-position benchmark.
3. **Spot escrow + collateral bridge worker** — idempotent spot↔perp transfers
   and escrow-vs-liability reconciliation.
4. **Index/mark service + funding/liquidation/ADL** — live marks, funding
   sweeps, incremental liquidation, grouped insurance and `decision_id` replay
   (decision-gated by D2/D4/D6/D8).
5. **`PerpLedgerService` control-plane CRD** and the perp terminal flow.
